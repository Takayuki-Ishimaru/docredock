//! Dependency-only Office (OOXML) text extraction for DOCX, PPTX and XLSX.
//!
//! All bytes come from the supplied `ZipArchive`; no filesystem or network
//! access happens here. Decompressed sizes, node counts and output lengths
//! are bounded so hostile archives cannot exhaust memory.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::sync::Arc;

use roxmltree::{Document, Node, ParsingOptions};

use crate::{
    layout,
    markdown_assets::Picture,
    model::{Block, BoxError, Format, Section},
    office_ocr,
    visual_inference,
    word_revisions::{
        self, RevisionKind, RevisionMode, RevisionReport, RevisionStyle, RevisionText,
    },
    word_structure::{self, Numbering, ParagraphFormat, ParagraphProperties, StyleFeatures},
    ContentPolicy, ReadOptions, RejectedRevisionPolicy, SlideLayout,
};

#[path = "office_source.rs"]
mod office_source;
#[path = "pptx_formatting.rs"]
pub(crate) mod pptx_formatting;
pub(crate) use office_source::render as render_source_html;
#[path = "sheet_blank_styles.rs"]
pub(crate) mod sheet_blank_styles;
#[path = "workbook_review/office.rs"]
pub(crate) mod workbook_review_source;
use sheet_blank_styles::SheetMasks;

const MAX_PART_BYTES: u64 = 64 << 20;
const MAX_TOTAL_BYTES: u64 = 256 << 20;
const MAX_XML_NODES: u32 = 4_000_000;
const MAX_TEXT_CHARS: usize = 4 << 20;
const MAX_TABLE_ROWS: usize = 100_000;
pub(crate) const MAX_SHEET_ROWS: usize = 1_048_576;
pub(crate) const MAX_SHEET_COLS: usize = 16_384;
const MAX_SHEET_CELLS: usize = 500_000;
const MAX_TOTAL_TEXT: usize = 8 << 20;

struct Visibility {
    policy: ContentPolicy,
    hidden_items: usize,
}

impl Visibility {
    fn includes(&self, hidden: bool) -> bool {
        !hidden || self.policy.includes_hidden()
    }

    fn included(&mut self, hidden: bool) {
        self.hidden_items += usize::from(hidden);
    }
}

pub(crate) const W_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://schemas.openxmlformats.org/wordprocessingml/2004/10/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const PKG_REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const P_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const A_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
const S_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];

struct Archive<R> {
    zip: zip::ZipArchive<R>,
    total: u64,
}

impl<R: Read + Seek> Archive<R> {
    fn read_part(&mut self, path: &str) -> Result<Vec<u8>, BoxError> {
        self.try_part(path)?
            .ok_or_else(|| format!("missing zip part '{path}'").into())
    }

    /// `Ok(None)` only when the entry is absent; open/decompression failures
    /// are errors so callers cannot mistake archive damage for absence.
    fn try_part(&mut self, path: &str) -> Result<Option<Vec<u8>>, BoxError> {
        crate::cancellation::checkpoint()?;
        let mut f = match self.zip.by_name(path) {
            Ok(f) => f,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(e) => return Err(format!("cannot open zip part '{path}': {e}").into()),
        };
        let mut buf = Vec::new();
        let read =
            crate::cancellation::reading((&mut f).take(MAX_PART_BYTES + 1)).read_to_end(&mut buf);
        crate::cancellation::checkpoint()?;
        read.map_err(|e| format!("cannot decompress part '{path}': {e}"))?;
        if buf.len() as u64 > MAX_PART_BYTES {
            return Err(format!("part '{path}' exceeds decompressed limit").into());
        }
        self.total = self.total.saturating_add(buf.len() as u64);
        if self.total > MAX_TOTAL_BYTES {
            return Err("archive decompressed size exceeds limit".into());
        }
        Ok(Some(buf))
    }
}

fn parse_xml<'a>(text: &'a str, part: &str) -> Result<Document<'a>, BoxError> {
    crate::cancellation::checkpoint()?;
    Document::parse_with_options(
        text,
        ParsingOptions {
            // DTDs and external entities are refused outright (XXE hardening).
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES,
            entity_resolver: None,
        },
    )
    .map_err(|e| format!("invalid XML in '{part}': {e}").into())
}

fn in_ns(n: &Node, set: &[&str]) -> bool {
    n.is_element() && n.tag_name().namespace().is_some_and(|u| set.contains(&u))
}

pub(crate) fn is_el(n: &Node, set: &[&str], local: &str) -> bool {
    in_ns(n, set) && n.tag_name().name() == local
}

pub(crate) fn child<'a, 'i>(n: &Node<'a, 'i>, set: &[&str], local: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| is_el(c, set, local))
}

/// Attribute lookup across the accepted namespace variants (transitional
/// and strict). Word qualifies `w:val`/`w:styleId`, so plain lookups miss.
pub(crate) fn attr<'a>(n: &Node<'a, '_>, set: &[&str], name: &str) -> Option<&'a str> {
    set.iter().find_map(|ns| n.attribute((*ns, name)))
}

const RID_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];

fn rid<'a>(n: &Node<'a, '_>) -> Option<&'a str> {
    attr(n, RID_NS, "id")
}

/// OOXML boolean attribute: absent or non-off value means "on".
fn flag_on(el: Option<Node>) -> bool {
    match el {
        None => false,
        Some(n) => match attr(&n, W_NS, "val") {
            None => true,
            Some(v) => !matches!(v, "0" | "false" | "none" | "off"),
        },
    }
}

struct Rel {
    target: String,
    external: bool,
    kind: String,
}

impl Rel {
    fn is_type(&self, name: &str) -> bool {
        RID_NS
            .iter()
            .any(|ns| self.kind.strip_prefix(ns).and_then(|s| s.strip_prefix('/')) == Some(name))
    }
}

fn read_rels<R: Read + Seek>(
    ar: &mut Archive<R>,
    rels_path: &str,
) -> Result<HashMap<String, Rel>, BoxError> {
    let bytes = ar.read_part(rels_path)?;
    parse_rels(bytes, rels_path)
}

fn parse_rels(bytes: Vec<u8>, rels_path: &str) -> Result<HashMap<String, Rel>, BoxError> {
    let text =
        String::from_utf8(bytes).map_err(|e| format!("'{rels_path}' is not valid UTF-8: {e}"))?;
    let doc = parse_xml(&text, rels_path)?;
    let mut map = HashMap::new();
    let root = doc.root_element();
    if !is_el(&root, &[PKG_REL_NS], "Relationships") {
        return Err(format!("'{rels_path}' has no Relationships element").into());
    }
    for n in root.children() {
        if !is_el(&n, &[PKG_REL_NS], "Relationship") {
            continue;
        }
        let id = n
            .attribute("Id")
            .ok_or_else(|| format!("'{rels_path}': Relationship without Id"))?
            .to_string();
        let target = n
            .attribute("Target")
            .ok_or_else(|| format!("'{rels_path}': Relationship '{id}' without Target"))?
            .to_string();
        let external = matches!(n.attribute("TargetMode"), Some("External"))
            || has_uri_scheme(&target)
            || target.starts_with('\\');
        let kind = n.attribute("Type").unwrap_or("").to_owned();
        if map
            .insert(
                id.clone(),
                Rel {
                    target,
                    external,
                    kind,
                },
            )
            .is_some()
        {
            return Err(format!("'{rels_path}': duplicate relationship id '{id}'").into());
        }
    }
    Ok(map)
}

fn read_styles_part<R: Read + Seek>(
    ar: &mut Archive<R>,
    source: &str,
    rels: &HashMap<String, Rel>,
    conventional_path: &str,
) -> Result<Option<(String, Vec<u8>)>, BoxError> {
    read_related_part(ar, source, rels, "styles", conventional_path)
}

fn read_related_part<R: Read + Seek>(
    ar: &mut Archive<R>,
    source: &str,
    rels: &HashMap<String, Rel>,
    kind: &str,
    conventional_path: &str,
) -> Result<Option<(String, Vec<u8>)>, BoxError> {
    let mut related = rels.values().filter(|rel| rel.is_type(kind));
    if let Some(rel) = related.next() {
        if related.next().is_some() {
            return Err(format!("'{source}' declares multiple {kind} relationships").into());
        }
        let path = resolve_part(source, rel)?;
        let bytes = ar.read_part(&path)?;
        Ok(Some((path, bytes)))
    } else {
        Ok(ar
            .try_part(conventional_path)?
            .map(|bytes| (conventional_path.to_owned(), bytes)))
    }
}

fn has_uri_scheme(target: &str) -> bool {
    match target.find(':') {
        Some(i) if i > 0 => target[..i]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.'),
        _ => false,
    }
}

/// Resolve a relationship target to a ZIP entry path under the virtual root.
/// External targets and any traversal outside the package are rejected.
fn resolve_part(source: &str, rel: &Rel) -> Result<String, BoxError> {
    if rel.external {
        return Err(format!(
            "external relationship target '{}' for part '{source}' is refused",
            rel.target
        )
        .into());
    }
    let t = rel.target.as_str();
    if t.is_empty() || t.starts_with("//") || t.contains(['\\', '?', '#']) {
        return Err(format!("invalid relationship target '{t}'").into());
    }
    let absolute = t.starts_with('/');
    let t = t.strip_prefix('/').unwrap_or(t);
    let mut stack: Vec<&str> = if absolute || t.is_empty() || source.is_empty() {
        Vec::new()
    } else {
        source[..source.rfind('/').unwrap_or(0)]
            .split('/')
            .filter(|s| !s.is_empty())
            .collect()
    };
    for seg in t.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(format!(
                        "relationship target '{}' escapes the package root",
                        rel.target
                    )
                    .into());
                }
            }
            _ => stack.push(seg),
        }
    }
    if stack.is_empty() {
        return Err("relationship target does not name a package part".into());
    }
    Ok(stack.join("/"))
}

#[derive(Default)]
struct Styles {
    default_hidden: bool,
    default_paragraph: Option<String>,
    default_character: Option<String>,
    map: HashMap<String, WordStyle>,
}

struct WordStyle {
    hidden: bool,
    based_on: Option<String>,
    features: StyleFeatures,
}

impl Styles {
    fn hidden(&self, id: &str) -> bool {
        let mut current = Some(id);
        for _ in 0..64 {
            let Some(cid) = current else { return false };
            let Some(style) = self.map.get(cid) else {
                // Unknown style id: nothing says it hides text.
                return false;
            };
            if style.hidden {
                return true;
            }
            current = style.based_on.as_deref();
        }
        true // cyclic style chain: fail closed
    }

    fn chain<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a StyleFeatures> {
        std::iter::successors(self.map.get(id), |style| {
            self.map.get(style.based_on.as_deref()?)
        })
        .take(64)
        .map(|style| &style.features)
    }
}

fn hidden_run_properties(rpr: Option<Node>) -> bool {
    ["vanish", "specVanish", "webHidden"]
        .iter()
        .any(|name| flag_on(rpr.and_then(|x| child(&x, W_NS, name))))
}

pub(crate) fn explicitly_hidden_word_run(run: Node<'_, '_>) -> bool {
    is_el(&run, W_NS, "r") && hidden_run_properties(child(&run, W_NS, "rPr"))
}

fn load_styles<R: Read + Seek>(
    ar: &mut Archive<R>,
    rels: &HashMap<String, Rel>,
) -> Result<Styles, BoxError> {
    let Some((path, bytes)) = read_styles_part(ar, "word/document.xml", rels, "word/styles.xml")?
    else {
        return Ok(Styles::default());
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("'{path}' is not valid UTF-8: {e}"))?;
    let doc = parse_xml(&text, &path)?;
    let root = doc.root_element();
    if !is_el(&root, W_NS, "styles") {
        return Err(format!("'{path}' has no w:styles element").into());
    }
    let mut st = Styles::default();
    // docDefaults/rPrDefault vanish applies to every paragraph and run that
    // does not override it; treated as hidden-style state.
    st.default_hidden = hidden_run_properties(
        child(&root, W_NS, "docDefaults")
            .and_then(|d| child(&d, W_NS, "rPrDefault"))
            .and_then(|d| child(&d, W_NS, "rPr")),
    );
    for s in root.children() {
        if !is_el(&s, W_NS, "style") {
            continue;
        }
        let Some(id) = attr(&s, W_NS, "styleId") else {
            continue;
        };
        if matches!(attr(&s, W_NS, "default"), Some("1" | "true" | "on")) {
            match attr(&s, W_NS, "type") {
                Some("paragraph") => st.default_paragraph = Some(id.to_owned()),
                Some("character") => st.default_character = Some(id.to_owned()),
                _ => (),
            }
        }
        let vanish = hidden_run_properties(child(&s, W_NS, "rPr"));
        let based_on = child(&s, W_NS, "basedOn")
            .and_then(|b| attr(&b, W_NS, "val"))
            .map(str::to_string);
        let style = WordStyle {
            hidden: vanish,
            based_on,
            features: StyleFeatures::read(s, id),
        };
        if st.map.insert(id.to_owned(), style).is_some() {
            return Err(format!("duplicate Word style '{id}'").into());
        }
    }
    Ok(st)
}

fn para_hidden(p: &Node, styles: &Styles) -> bool {
    if styles.default_hidden {
        // docDefaults vanish with no per-paragraph override seen: fail closed.
        return true;
    }
    let ppr = child(p, W_NS, "pPr");
    if let Some(id) = ppr
        .and_then(|x| child(&x, W_NS, "pStyle"))
        .and_then(|e| attr(&e, W_NS, "val"))
        .or(styles.default_paragraph.as_deref())
    {
        if styles.hidden(id) {
            return true;
        }
    }
    false
}

fn push_capped(out: &mut String, s: &str) -> Result<(), BoxError> {
    if out.len() + s.len() > MAX_TEXT_CHARS {
        return Err("extracted text exceeds output limit".into());
    }
    out.push_str(s);
    Ok(())
}

fn docx_run_hidden(r: &Node, styles: &Styles) -> bool {
    let rpr = child(r, W_NS, "rPr");
    hidden_run_properties(rpr)
        || styles.default_hidden
        || rpr
            .and_then(|x| child(&x, W_NS, "rStyle"))
            .and_then(|e| attr(&e, W_NS, "val"))
            .or(styles.default_character.as_deref())
            .is_some_and(|id| styles.hidden(id))
}

fn docx_hidden_by_style(node: Node<'_, '_>, styles: &Styles) -> bool {
    node.ancestors().any(|parent| {
        is_el(&parent, W_NS, "r") && docx_run_hidden(&parent, styles)
            || is_el(&parent, W_NS, "p") && para_hidden(&parent, styles)
    })
}

struct WordProjection<'a> {
    styles: &'a Styles,
    visibility: &'a mut Visibility,
    revisions: RevisionMode,
    readable: bool,
    numbering: Numbering,
    hyperlinks: HashMap<String, Arc<str>>,
    pictures: HashMap<usize, Vec<Picture>>,
    metadata: bool,
    check_final_table_grid: bool,
    final_table_grid_unresolved: bool,
}

fn paragraph_format(p: &Node, context: &mut WordProjection) -> ParagraphFormat {
    let properties = child(p, W_NS, "pPr");
    let style = properties
        .and_then(|node| child(&node, W_NS, "pStyle"))
        .and_then(|node| attr(&node, W_NS, "val"))
        .or(context.styles.default_paragraph.as_deref());
    let mut effective = ParagraphProperties::read(properties);
    let mut heading = None;
    let mut code = false;
    let mut list_level = None;
    if let Some(style) = style {
        heading = word_structure::heading_style(style);
        code = word_structure::code_style(style);
        for features in context.styles.chain(style) {
            effective.inherit(features.properties);
            heading = heading.or(features.heading);
            code |= features.code;
            list_level = list_level.or(features.list_level);
        }
    }
    if let Some(item) = effective.number_id.filter(|id| *id != 0).and_then(|id| {
        context
            .numbering
            .next(id, effective.number_level, style, list_level)
    }) {
        ParagraphFormat::List(item)
    } else if let Some(level) = effective
        .outline
        .map(|value| (value < 9).then_some(value as u8 + 1))
        .unwrap_or(heading)
    {
        ParagraphFormat::Heading(level)
    } else if code {
        ParagraphFormat::Code
    } else {
        ParagraphFormat::Body
    }
}

fn word_hyperlinks(relationships: &HashMap<String, Rel>) -> HashMap<String, Arc<str>> {
    relationships
        .iter()
        .filter(|(_, rel)| rel.external && rel.is_type("hyperlink"))
        .filter_map(|(id, rel)| {
            word_structure::hyperlink_target(&rel.target)
                .map(|target| (id.clone(), Arc::from(target)))
        })
        .collect()
}

fn load_word_numbering<R: Read + Seek>(
    ar: &mut Archive<R>,
    part: &str,
    rels: &HashMap<String, Rel>,
) -> Result<Numbering, BoxError> {
    let Some((path, bytes)) = read_related_part(ar, part, rels, "numbering", "word/numbering.xml")?
    else {
        return Ok(Numbering::default());
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("'{path}' is not valid UTF-8: {e}"))?;
    let doc = parse_xml(&text, &path)?;
    let root = doc.root_element();
    if !is_el(&root, W_NS, "numbering") {
        return Err(format!("'{path}' has no w:numbering element").into());
    }
    Ok(Numbering::read(root))
}

fn run_text(
    r: &Node,
    paragraph_hidden: bool,
    context: &mut WordProjection,
    out: &mut RevisionText,
    rich_paragraph: bool,
    link: Option<&Arc<str>>,
) -> Result<(), BoxError> {
    let hidden = context.metadata || paragraph_hidden || docx_run_hidden(r, context.styles);
    if !context.visibility.includes(hidden) || !word_revisions::keep_node(*r, context.revisions) {
        return Ok(());
    }
    let start = out.len();
    let kind = (context.revisions == RevisionMode::Markup)
        .then(|| word_revisions::revision_kind(*r))
        .flatten();
    let style = if rich_paragraph {
        let code_style = child(r, W_NS, "rPr")
            .and_then(|node| child(&node, W_NS, "rStyle"))
            .and_then(|node| attr(&node, W_NS, "val"))
            .is_some_and(|id| {
                word_structure::code_style(id) || context.styles.chain(id).any(|style| style.code)
            });
        RevisionStyle::from_readable_run(*r, code_style)
    } else if kind.is_some() {
        RevisionStyle::from_run(*r)
    } else {
        RevisionStyle::default()
    };
    for c in r.children() {
        if !in_ns(&c, W_NS) {
            continue;
        }
        let (text, mark) = match c.tag_name().name() {
            "t" => (c.text().unwrap_or(""), kind),
            "delText" if context.revisions == RevisionMode::Markup => {
                (c.text().unwrap_or(""), Some(RevisionKind::Deleted))
            }
            "tab" => ("\t", kind),
            "br" | "cr" => ("\n", kind),
            "noBreakHyphen" => ("-", kind),
            _ => continue,
        };
        if out.len() + text.len() > MAX_TEXT_CHARS {
            return Err("extracted text exceeds output limit".into());
        }
        out.push_linked(text, mark, style, link);
    }
    context.visibility.included(hidden && out.len() > start);
    Ok(())
}

fn docx_paragraph(
    p: &Node,
    context: &mut WordProjection,
    out: &mut RevisionText,
    rich_paragraph: bool,
) -> Result<bool, BoxError> {
    let hidden = context.metadata || para_hidden(p, context.styles);
    if !context.visibility.includes(hidden) || !word_revisions::keep_node(*p, context.revisions) {
        return Ok(false);
    }
    // Fidelity limit: runs inside nested content controls are picked up via
    // descendants(); field results are taken as-is. Runs nested inside a
    // run (w:ins/w:del revisions) are handled by run_text's ancestor check.
    for r in p.descendants().filter(|node| {
        is_el(node, W_NS, "r")
            && !node
                .ancestors()
                .skip(1)
                .take_while(|ancestor| ancestor != p)
                .any(|ancestor| {
                    ["r", "p", "txbxContent"]
                        .into_iter()
                        .any(|name| is_el(&ancestor, W_NS, name))
                })
    }) {
        if context.readable && !visual_inference::alternate_visible(r) {
            continue;
        }
        let link = rich_paragraph
            .then(|| {
                r.ancestors()
                    .take_while(|node| node != p)
                    .find(|node| is_el(node, W_NS, "hyperlink"))
            })
            .flatten()
            .and_then(|node| rid(&node))
            .and_then(|id| context.hyperlinks.get(id))
            .cloned();
        run_text(&r, hidden, context, out, rich_paragraph, link.as_ref())?;
    }
    Ok(true)
}

fn append_word_span(output: &mut RevisionText, text: RevisionText) -> Result<(), BoxError> {
    if output.len() + text.len() > MAX_TEXT_CHARS {
        return Err("extracted text exceeds output limit".into());
    }
    output.append(text);
    Ok(())
}

fn append_word_textboxes(
    anchor: Node<'_, '_>,
    context: &mut WordProjection,
    output: &mut Vec<Block>,
    depth: u32,
) -> Result<(), BoxError> {
    let mut enclosing_end = 0;
    for textbox in anchor
        .descendants()
        .filter(|node| is_el(node, W_NS, "txbxContent"))
    {
        let range = textbox.range();
        if range.start < enclosing_end {
            continue;
        }
        enclosing_end = range.end;
        crate::cancellation::checkpoint()?;
        if !visual_inference::alternate_visible(textbox)
            || !word_revisions::keep_node(textbox, context.revisions)
        {
            continue;
        }
        let Some(drawing_hidden) = word_structure::textbox_hidden(textbox) else {
            continue;
        };
        let hidden =
            context.metadata || drawing_hidden || docx_hidden_by_style(textbox, context.styles);
        if !context.visibility.includes(hidden) {
            continue;
        }
        let was_metadata = context.metadata;
        context.metadata = hidden;
        let projected = docx_walk(&textbox, context, output, depth + 1);
        context.metadata = was_metadata;
        projected?;
    }
    Ok(())
}

fn docx_cell_text(
    tc: &Node,
    context: &mut WordProjection,
    depth: u32,
) -> Result<RevisionText, BoxError> {
    let mut cell = RevisionText::default();
    let mut blocks = Vec::new();
    docx_walk(tc, context, &mut blocks, depth)?;
    for block in blocks {
        if context.readable
            && match &block {
                Block::Paragraph(text) => text.trim().is_empty(),
                Block::RevisionParagraph(text) => text.is_blank(),
                _ => false,
            }
        {
            continue;
        }
        if !cell.is_empty() {
            cell.push("\n", None);
        }
        match block {
            Block::Paragraph(text) => {
                let mut span = RevisionText::default();
                span.push(&text, None);
                append_word_span(&mut cell, span)?;
            }
            Block::RevisionParagraph(text) => append_word_span(&mut cell, text)?,
            Block::Table(rows) => {
                for (row_index, row) in rows.into_iter().enumerate() {
                    if row_index != 0 {
                        cell.push("\n", None);
                    }
                    for (column_index, text) in row.into_iter().enumerate() {
                        if column_index != 0 {
                            cell.push(if context.readable { " / " } else { "\t" }, None);
                        }
                        let mut span = RevisionText::default();
                        span.push(&text, None);
                        append_word_span(&mut cell, span)?;
                    }
                }
            }
            Block::RevisionTable(rows) => {
                for (row_index, row) in rows.into_iter().enumerate() {
                    if row_index != 0 {
                        cell.push("\n", None);
                    }
                    for (column_index, text) in row.into_iter().enumerate() {
                        if column_index != 0 {
                            cell.push(if context.readable { " / " } else { "\t" }, None);
                        }
                        append_word_span(&mut cell, text)?;
                    }
                }
            }
            Block::Diagram(_) => {
                unreachable!("visual projections are appended outside the Word text walk")
            }
            Block::WordBreak(_) => unreachable!("page and section markers are outside Word tables"),
            Block::Picture(picture) => cell.push(picture.alt(), None),
            Block::PptxText(_) => unreachable!("PowerPoint text is absent from the Word text walk"),
        }
    }
    Ok(cell)
}

fn docx_table(
    tbl: &Node,
    context: &mut WordProjection,
    blocks: &mut Vec<Block>,
    depth: u32,
) -> Result<(), BoxError> {
    let mut rows = Vec::new();
    for tr in tbl.children().filter(|n| is_el(n, W_NS, "tr")) {
        if !word_revisions::keep_node(tr, context.revisions) {
            continue;
        }
        let mut row = Vec::new();
        for tc in tr.children().filter(|n| is_el(n, W_NS, "tc")) {
            let tcpr = child(&tc, W_NS, "tcPr");
            if !word_revisions::keep_node(tc, context.revisions) {
                continue;
            }
            let vm = tcpr.and_then(|x| child(&x, W_NS, "vMerge"));
            if vm.is_some() && !flag_on_val(vm) {
                row.push(RevisionText::default());
                continue;
            }
            row.push(docx_cell_text(&tc, context, depth + 1)?);
        }
        rows.push(row);
        if rows.len() > MAX_TABLE_ROWS {
            return Err("Office table exceeds the row limit".into());
        }
    }
    if context.check_final_table_grid
        && word_revisions::final_table_grid_has_ambiguous_columns(*tbl)
    {
        context.final_table_grid_unresolved = true;
        for row in rows {
            let mut text = String::new();
            for (index, cell) in row.into_iter().enumerate() {
                if index > 0 {
                    push_capped(&mut text, " / ")?;
                }
                push_capped(&mut text, &cell.into_text())?;
            }
            blocks.push(Block::Paragraph(text));
        }
    } else if context.readable || rows.iter().flatten().any(RevisionText::has_marks) {
        blocks.push(Block::RevisionTable(rows));
    } else {
        blocks.push(Block::Table(
            rows.into_iter()
                .map(|row| row.into_iter().map(RevisionText::into_text).collect())
                .collect(),
        ));
    }
    Ok(())
}

fn word_section_orientation(properties: Node<'_, '_>) -> crate::model::WordBreak {
    if child(&properties, W_NS, "pgSz").and_then(|size| attr(&size, W_NS, "orient"))
        == Some("landscape")
    {
        crate::model::WordBreak::Landscape
    } else {
        crate::model::WordBreak::Portrait
    }
}

fn word_paragraph_section<'a, 'input>(paragraph: &Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    child(paragraph, W_NS, "pPr").and_then(|properties| child(&properties, W_NS, "sectPr"))
}

fn word_body_orientations<'a, 'input>(
    body: Node<'a, 'input>,
) -> impl Iterator<Item = crate::model::WordBreak> + use<'a, 'input> {
    body.children().filter_map(|node| {
        if is_el(&node, W_NS, "sectPr") {
            Some(word_section_orientation(node))
        } else {
            word_paragraph_section(&node).map(word_section_orientation)
        }
    })
}

fn word_page_break(paragraph: &Node, context: &WordProjection) -> bool {
    if !context
        .visibility
        .includes(para_hidden(paragraph, context.styles))
    {
        return false;
    }
    let properties = child(paragraph, W_NS, "pPr");
    if flag_on(properties.and_then(|p| child(&p, W_NS, "pageBreakBefore"))) {
        return true;
    }
    let mut only_breaks = false;
    for node in paragraph.descendants().filter(Node::is_element) {
        if !word_revisions::keep_node(node, context.revisions)
            || !context
                .visibility
                .includes(docx_hidden_by_style(node, context.styles))
        {
            continue;
        }
        if is_el(&node, W_NS, "br") && attr(&node, W_NS, "type") == Some("page") {
            only_breaks = true;
        } else if in_ns(&node, W_NS) {
            match node.tag_name().name() {
                "drawing" | "pict" | "object" => return false,
                "t" | "delText" if node.text().is_some_and(|text| !text.trim().is_empty()) => {
                    return false;
                }
                _ => (),
            }
        }
    }
    only_breaks
}

fn deduplicate_word_furniture(items: &mut Vec<Block>) {
    use std::collections::{BTreeSet, HashSet};
    let text = items
        .iter()
        .filter_map(|block| match block {
            Block::Paragraph(text) => Some(text.trim().to_owned()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let mut seen = HashSet::new();
    items.retain(|block| {
        let Block::Paragraph(value) = block else {
            return true;
        };
        let value = value.trim();
        if value.is_empty() || !seen.insert(value.to_owned()) {
            return false;
        }
        // A section-specific header may repeat the complete base heading and
        // add a parenthesized section name. Its qualified form retains both.
        for (open, close) in [('（', '）'), ('(', ')')] {
            for separator in ["", " "] {
                let prefix = format!("{value}{separator}{open}");
                if text
                    .range(prefix.clone()..)
                    .take_while(|candidate| candidate.starts_with(&prefix))
                    .any(|candidate| candidate.ends_with(close))
                {
                    return false;
                }
            }
        }
        true
    });
}

fn flag_on_val(el: Option<Node>) -> bool {
    match el {
        None => false,
        Some(n) => match attr(&n, W_NS, "val") {
            None | Some("continue") => false,
            Some("restart") => true,
            Some(v) => !matches!(v, "0" | "false" | "none" | "off"),
        },
    }
}

fn docx_walk(
    container: &Node,
    context: &mut WordProjection,
    blocks: &mut Vec<Block>,
    depth: u32,
) -> Result<(), BoxError> {
    if depth > 64 {
        return Err("document nesting deeper than 64 levels".into());
    }
    let mut orientations = (context.readable && is_el(container, W_NS, "body"))
        .then(|| word_body_orientations(*container))
        .into_iter()
        .flatten();
    let mut orientation = orientations.next();
    if let Some(crate::model::WordBreak::Landscape) = orientation {
        blocks.push(Block::WordBreak(crate::model::WordBreak::Landscape));
    }
    for n in container.children() {
        if !word_revisions::keep_node(n, context.revisions) {
            continue;
        }
        let paragraph_outside_table =
            is_el(&n, W_NS, "p") && !n.ancestors().any(|p| is_el(&p, W_NS, "tbl"));
        if context.readable && paragraph_outside_table && word_page_break(&n, context) {
            blocks.push(Block::WordBreak(crate::model::WordBreak::Page));
        }
        if is_el(&n, W_NS, "p") {
            let mut text = RevisionText::default();
            let rich_paragraph = context.readable && paragraph_outside_table;
            if docx_paragraph(&n, context, &mut text, rich_paragraph)? {
                if rich_paragraph {
                    text.set_paragraph_format(paragraph_format(&n, context));
                }
                blocks.push(if text.has_marks() || text.has_formatting() {
                    Block::RevisionParagraph(text)
                } else {
                    Block::Paragraph(text.into_text())
                });
            }
            if context.readable {
                if let Some(pictures) = context.pictures.remove(&n.range().start) {
                    blocks.extend(pictures.into_iter().map(Block::Picture));
                }
                append_word_textboxes(n, context, blocks, depth)?;
            }
        } else if is_el(&n, W_NS, "tbl") {
            docx_table(&n, context, blocks, depth)?;
        } else if is_el(&n, W_NS, "sdt") {
            if let Some(content) = child(&n, W_NS, "sdtContent") {
                docx_walk(&content, context, blocks, depth + 1)?;
            }
        } else if word_revisions::is_wrapper(n) {
            docx_walk(&n, context, blocks, depth + 1)?;
        } else if context.readable {
            if let Some(branch) = visual_inference::selected_alternate_branch(n) {
                docx_walk(&branch, context, blocks, depth + 1)?;
            }
        }
        if context.revisions == RevisionMode::Markup
            && (paragraph_outside_table || is_el(&n, W_NS, "tbl"))
        {
            let notes = word_revisions::notes_for_block(n, |node| {
                context
                    .visibility
                    .includes(context.metadata || docx_hidden_by_style(node, context.styles))
            });
            blocks.extend(notes.into_iter().map(Block::Paragraph));
        }
        if word_paragraph_section(&n).is_some() {
            if let Some(next) = orientations.next() {
                if Some(next) != orientation {
                    blocks.push(Block::WordBreak(next));
                }
                orientation = Some(next);
            }
        }
    }
    Ok(())
}

fn word_pictures<R: Read + Seek>(
    archive: &mut Archive<R>,
    source: &str,
    body: Node,
    relationships: &HashMap<String, Rel>,
    styles: &Styles,
) -> Result<HashMap<usize, Vec<Picture>>, BoxError> {
    const EMU_PER_CSS_PIXEL: u32 = 9_525;
    let mut visible = HashMap::new();
    for drawing in body.descendants().filter(|node| is_el(node, W_NS, "drawing")) {
        crate::cancellation::checkpoint()?;
        if !word_revisions::keep_node(drawing, RevisionMode::Final)
            || !visual_inference::alternate_visible(drawing)
            || docx_hidden_by_style(drawing, styles)
            || drawing.ancestors().any(|node| {
                is_el(&node, W_NS, "tbl") || is_el(&node, W_NS, "txbxContent")
            })
        {
            continue;
        }
        let Some(paragraph) = drawing.ancestors().find(|node| is_el(node, W_NS, "p")) else {
            continue;
        };
        let Some(frame) = drawing.children().find(|node| {
            is_el(node, layout::WORD_DRAWING_NS, "inline")
                || is_el(node, layout::WORD_DRAWING_NS, "anchor")
        }) else {
            continue;
        };
        let Some(properties) = layout::word_picture_properties(frame) else {
            continue;
        };
        let alt = ["descr", "name"]
            .into_iter()
            .filter_map(|name| properties.attribute(name))
            .find(|value| !value.trim().is_empty())
            .unwrap_or("Word picture");
        let dimensions = child(&frame, layout::WORD_DRAWING_NS, "extent").and_then(|extent| {
            let pixels = |name| {
                let emu = extent.attribute(name)?.parse::<u32>().ok()?;
                Some(emu.checked_add(EMU_PER_CSS_PIXEL / 2)? / EMU_PER_CSS_PIXEL)
            };
            Some((pixels("cx")?, pixels("cy")?))
        });
        visible.insert(drawing.range().start, (paragraph.range().start, alt, dimensions));
    }
    if visible.is_empty() {
        return Ok(HashMap::new());
    }

    // The optional render pass has the same archive cap. Its repeated reads do not
    // consume the remaining budget for native headers, footnotes, and endnotes.
    let native_read_bytes = archive.total;
    let rendered = office_source::render_word(archive, source, relationships);
    archive.total = native_read_bytes;
    crate::cancellation::checkpoint()?;
    let Ok(rendered) = rendered else {
        return Ok(HashMap::new());
    };
    let mut pictures = HashMap::<_, Vec<_>>::new();
    let mut rendered_bytes = 0usize;
    let mut source_order = office_ocr::word_picture_tags(&rendered).collect::<Vec<_>>();
    source_order.sort_unstable_by_key(|(position, _, _)| *position);
    for (position, can_recognize, data) in source_order.into_iter().take(256) {
        crate::cancellation::checkpoint()?;
        let Some((paragraph, alt, dimensions)) = visible.remove(&position) else {
            continue;
        };
        let Some(png) = office_ocr::rasterize_word_picture(data) else {
            continue;
        };
        rendered_bytes += png.len();
        if rendered_bytes > 128 * 1024 * 1024 {
            break;
        }
        if let Some(mut picture) = Picture::new(png, alt.to_owned(), dimensions) {
            if can_recognize {
                picture.enable_ocr();
            }
            pictures.entry(paragraph).or_default().push(picture);
        }
    }
    Ok(pictures)
}

fn read_docx<R: Read + Seek>(
    ar: &mut Archive<R>,
    visibility: &mut Visibility,
    options: ReadOptions,
    readable: bool,
) -> Result<(Vec<Section>, RevisionReport), BoxError> {
    const BODY_PART: &str = "word/document.xml";
    let text = part_text(ar, BODY_PART)?;
    let rels = part_relationships(ar, BODY_PART)?;
    let styles = load_styles(ar, &rels)?;
    let doc = parse_xml(&text, BODY_PART)?;
    let body = doc
        .root_element()
        .children()
        .find(|n| is_el(n, W_NS, "body"))
        .ok_or("word/document.xml has no w:body element")?;
    let mut blocks = Vec::new();
    let mut revisions = RevisionReport::inspect(body);
    let mut context = WordProjection {
        styles: &styles,
        visibility,
        revisions: options.revisions,
        readable,
        numbering: if readable {
            load_word_numbering(ar, BODY_PART, &rels)?
        } else {
            Numbering::default()
        },
        hyperlinks: if readable {
            word_hyperlinks(&rels)
        } else {
            HashMap::new()
        },
        pictures: if readable {
            word_pictures(ar, &text, body, &rels, &styles)?
        } else {
            HashMap::new()
        },
        metadata: false,
        check_final_table_grid: readable && options.revisions == RevisionMode::Final,
        final_table_grid_unresolved: false,
    };
    docx_walk(&body, &mut context, &mut blocks, 0)?;
    context.pictures.clear();
    if !readable {
        return Ok((
            vec![Section {
                title: None,
                blocks,
            }],
            revisions,
        ));
    }
    if options.include_diagrams {
        let project = |include_hidden| {
            visual_inference::drawingml_when(
                body,
                Format::Docx,
                options.visual_inference,
                include_hidden,
                options.revisions == RevisionMode::Markup,
                |node| include_hidden || !docx_hidden_by_style(node, &styles),
            )
        };
        let include_hidden = options.content_policy.includes_hidden();
        let diagram = project(include_hidden);
        context
            .visibility
            .included(include_hidden && visible_diagram(&diagram) && diagram != project(false));
        blocks.extend(diagram);
    }
    let mut auxiliary = Vec::new();
    for (kind, fallback, title, metadata) in [
        ("header", None, "Headers", false),
        ("footer", None, "Footers", false),
        ("footnotes", Some("word/footnotes.xml"), "Footnotes", false),
        ("endnotes", Some("word/endnotes.xml"), "Endnotes", false),
        ("comments", Some("word/comments.xml"), "Comments", true),
    ] {
        let mut paths = rels
            .values()
            .filter(|rel| rel.is_type(kind) && !rel.external)
            .map(|rel| resolve_part(BODY_PART, rel))
            .collect::<Result<Vec<_>, _>>()?;
        if paths.is_empty() {
            paths.extend(
                fallback
                    .filter(|path| ar.zip.index_for_name(path).is_some())
                    .map(str::to_owned),
            );
        }
        paths.sort_unstable();
        paths.dedup();
        let mut items = Vec::new();
        for path in paths {
            let xml = part_text(ar, &path)?;
            let data = parse_xml(&xml, &path)?;
            let root = data.root_element();
            revisions.merge(RevisionReport::inspect(root));
            if metadata && !options.content_policy.includes_hidden()
                || !metadata && options.content_policy == ContentPolicy::Sanitized
            {
                continue;
            }
            context.hyperlinks = word_hyperlinks(&part_relationships(ar, &path)?);
            context.numbering.clear_counters();
            context.metadata = metadata;
            if matches!(kind, "header" | "footer") {
                docx_walk(&root, &mut context, &mut items, 0)?;
            } else {
                let element = match kind {
                    "footnotes" => "footnote",
                    "endnotes" => "endnote",
                    _ => "comment",
                };
                for node in root.children().filter(|node| is_el(node, W_NS, element)) {
                    if metadata
                        || !matches!(
                            attr(&node, W_NS, "type"),
                            Some("separator" | "continuationSeparator" | "continuationNotice")
                        )
                    {
                        docx_walk(&node, &mut context, &mut items, 0)?;
                    }
                }
            }
        }
        if matches!(kind, "header" | "footer") {
            deduplicate_word_furniture(&mut items);
        }
        if !items.is_empty() {
            auxiliary.push(Section {
                title: Some(title.into()),
                blocks: items,
            });
        }
    }
    revisions.final_table_grid_unresolved = context.final_table_grid_unresolved;
    revisions
        .validate(
            options.revisions,
            options.content_policy == ContentPolicy::Sanitized,
            options.allow_revision_sharing,
        )
        .map_err(RejectedRevisionPolicy)?;
    let mut sections = vec![Section {
        title: None,
        blocks,
    }];
    sections.extend(auxiliary);
    Ok((sections, revisions))
}

fn pptx_paragraph(p: &Node, out: &mut String) -> Result<(), BoxError> {
    if p.ancestors()
        .any(|n| is_el(&n, A_NS, "del") || is_el(&n, P_NS, "del"))
    {
        return Ok(());
    }
    for r in p.children().filter(|n| in_ns(n, A_NS)) {
        match r.tag_name().name() {
            "br" => push_capped(out, "\n")?,
            "r" | "fld" => {
                if let Some(text) = child(&r, A_NS, "t").and_then(|n| n.text()) {
                    push_capped(out, text)?;
                }
            }
            _ => (),
        }
    }
    Ok(())
}

fn pptx_txbody(tb: &Node, blocks: &mut Vec<Block>) -> Result<(), BoxError> {
    for p in tb.children().filter(|n| is_el(n, A_NS, "p")) {
        let mut text = String::new();
        pptx_paragraph(&p, &mut text)?;
        blocks.push(Block::Paragraph(text));
    }
    Ok(())
}

const MAX_PPTX_TABLE_MERGE_BYTES: usize = 64 << 20;

fn pptx_table(
    tbl: &Node,
    blocks: &mut Vec<Block>,
    readable: bool,
    merge_budget: &std::cell::Cell<usize>,
) -> Result<(), BoxError> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut vertical_merges = HashMap::<usize, (usize, usize)>::new();
    for tr in tbl.children().filter(|n| is_el(n, A_NS, "tr")) {
        let row_index = rows.len();
        let mut row: Vec<String> = Vec::new();
        for (column, tc) in tr
            .children()
            .filter(|n| is_el(n, A_NS, "tc"))
            .enumerate()
        {
            let mut text = String::new();
            if readable {
                // DrawingML keeps an explicit cell for each covered grid position.
                let merge_flag = |name| matches!(tc.attribute(name), Some("1" | "true"));
                if merge_flag("hMerge") {
                    vertical_merges.remove(&column);
                    row.push(text);
                    continue;
                }
                if merge_flag("vMerge") {
                    if let Some(&(start, end)) = vertical_merges.get(&column) {
                        if row_index < end {
                            let anchor = &rows[start][column];
                            let available = merge_budget.get().checked_sub(anchor.len()).ok_or(
                                "PowerPoint table merge expansion exceeds the presentation limit.",
                            )?;
                            merge_budget.set(available);
                            text.push_str(anchor);
                        }
                    }
                    row.push(text);
                    continue;
                }

                vertical_merges.remove(&column);
                if let Some(span) = tc
                    .attribute("rowSpan")
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|&span| span > 1)
                {
                    vertical_merges.insert(column, (row_index, row_index.saturating_add(span)));
                }
            }
            let mut first = true;
            // Cell paragraphs live inside a:txBody, not directly under a:tc.
            if let Some(tb) = child(&tc, A_NS, "txBody") {
                for p in tb.children().filter(|n| is_el(n, A_NS, "p")) {
                    if !first {
                        push_capped(&mut text, "\n")?;
                    }
                    first = false;
                    pptx_paragraph(&p, &mut text)?;
                }
            }
            row.push(text);
        }
        rows.push(row);
        if rows.len() > MAX_TABLE_ROWS {
            return Err("Office table exceeds the row limit".into());
        }
    }
    blocks.push(Block::Table(rows));
    Ok(())
}

struct PptxSlideContent<'a> {
    consumed: &'a std::collections::HashSet<&'a str>,
    styles: Option<pptx_formatting::SlideStyles<'a>>,
    title: Option<roxmltree::NodeId>,
    path: &'a str,
    relationships: &'a HashMap<String, Rel>,
    dimensions: Option<(i64, i64)>,
    table_merge_budget: &'a std::cell::Cell<usize>,
}

fn pptx_container<R: Read + Seek>(
    archive: &mut Archive<R>,
    container: &Node,
    blocks: &mut Vec<Block>,
    depth: u32,
    parent_hidden: bool,
    visibility: &mut Visibility,
    slide: &PptxSlideContent<'_>,
) -> Result<(), BoxError> {
    if depth > 64 {
        return Err("shape tree nesting deeper than 64 levels".into());
    }
    for n in container.children() {
        let properties = match n.tag_name().name() {
            "sp" => "nvSpPr",
            "grpSp" => "nvGrpSpPr",
            "graphicFrame" => "nvGraphicFramePr",
            "pic" => "nvPicPr",
            _ => continue,
        };
        let nonvisual = child(&n, P_NS, properties).and_then(|props| child(&props, P_NS, "cNvPr"));
        let hidden = parent_hidden
            || nonvisual
                .is_some_and(|props| matches!(props.attribute("hidden"), Some("1" | "true")));
        if !visibility.includes(hidden) {
            continue;
        }
        let start = blocks.len();
        if is_el(&n, P_NS, "sp") {
            if nonvisual
                .and_then(|props| props.attribute("id"))
                .is_some_and(|id| slide.consumed.contains(id))
            {
                continue;
            }
            if let Some(tb) = child(&n, P_NS, "txBody").or_else(|| child(&n, A_NS, "txBody")) {
                if let Some(styles) = &slide.styles {
                    if slide.title == Some(n.id()) {
                        visibility.included(hidden);
                    } else {
                        let text = styles.text(&n, tb)?;
                        if !text.is_blank() {
                            blocks.push(Block::PptxText(text));
                        }
                    }
                } else {
                    pptx_txbody(&tb, blocks)?;
                }
            }
        } else if is_el(&n, P_NS, "grpSp") {
            pptx_container(archive, &n, blocks, depth + 1, hidden, visibility, slide)?;
            continue;
        } else if is_el(&n, P_NS, "graphicFrame") {
            if let Some(tbl) = n.descendants().find(|x| is_el(x, A_NS, "tbl")) {
                pptx_table(&tbl, blocks, slide.styles.is_some(), slide.table_merge_budget)?;
            } else if slide.styles.is_some() {
                pptx_formatting::graphic_text(
                    archive,
                    slide.path,
                    slide.relationships,
                    &n,
                    visibility.policy.includes_hidden(),
                    blocks,
                )?;
            }
        } else if slide.styles.is_some() && depth == 0 && is_el(&n, P_NS, "pic") {
            let embedded = pptx_formatting::visible_picture(&n, slide.dimensions)
                .and_then(|blip| attr(&blip, RID_NS, "embed"))
                .and_then(|id| slide.relationships.get(id));
            if let Some(layout::Asset::Picture(bytes)) =
                slide_picture(archive, slide.path, embedded)?
            {
                let alt = nonvisual
                    .and_then(|properties| {
                        properties
                            .attribute("descr")
                            .or_else(|| properties.attribute("name"))
                    })
                    .unwrap_or("Slide image");
                if let Some(picture) = crate::markdown_assets::Picture::new(bytes, alt.into(), None)
                {
                    blocks.push(Block::Picture(picture));
                }
            }
        }
        visibility.included(hidden && blocks.len() > start);
    }
    Ok(())
}

const PRESENTATION: &str = "ppt/presentation.xml";
const PRESENTATION_RELS: &str = "ppt/_rels/presentation.xml.rels";

fn part_text<R: Read + Seek>(ar: &mut Archive<R>, path: &str) -> Result<String, BoxError> {
    String::from_utf8(ar.read_part(path)?)
        .map_err(|error| format!("'{path}' is not valid UTF-8: {error}").into())
}

fn pptx_slide_parts<R: Read + Seek>(
    ar: &mut Archive<R>,
    root: &Node,
) -> Result<Vec<String>, BoxError> {
    // Local relationships only; external slide targets are refused.
    let rels = read_rels(ar, PRESENTATION_RELS)?;
    let sldlst = child(root, P_NS, "sldIdLst").ok_or("ppt/presentation.xml has no p:sldIdLst")?;
    sldlst
        .children()
        .filter(|n| is_el(n, P_NS, "sldId"))
        .map(|sid| {
            let rid = rid(&sid).ok_or("p:sldId element without r:id")?;
            let rel = rels
                .get(rid)
                .filter(|rel| rel.is_type("slide"))
                .ok_or_else(|| {
                    format!("presentation.xml.rels has no slide relationship '{rid}'")
                })?;
            resolve_part(PRESENTATION, rel)
        })
        .collect()
}

fn read_pptx<R: Read + Seek>(
    ar: &mut Archive<R>,
    visibility: &mut Visibility,
    options: ReadOptions,
    readable: bool,
) -> Result<Vec<Section>, BoxError> {
    let text = part_text(ar, PRESENTATION)?;
    let doc = parse_xml(&text, PRESENTATION)?;
    let dimensions = pptx_formatting::slide_dimensions(&doc.root_element());
    let mut style_cache = pptx_formatting::StyleCache::new(&doc.root_element());
    let table_merge_budget = std::cell::Cell::new(MAX_PPTX_TABLE_MERGE_BYTES);
    let mut sections = Vec::new();
    for (idx, path) in pptx_slide_parts(ar, &doc.root_element())?
        .into_iter()
        .enumerate()
    {
        let stext = part_text(ar, &path)?;
        let sdoc = parse_xml(&stext, &path)?;
        let sroot = sdoc.root_element();
        let hidden = matches!(sroot.attribute("show"), Some("0" | "false"));
        if !visibility.includes(hidden) {
            continue;
        }
        let diagram = if readable && options.include_diagrams {
            let project = |include_hidden| {
                visual_inference::drawingml(
                    sroot,
                    Format::Pptx,
                    options.visual_inference,
                    include_hidden,
                    false,
                )
            };
            let include_hidden = visibility.policy.includes_hidden();
            let diagram = project(include_hidden);
            visibility.included(
                include_hidden
                    && visible_diagram(&diagram)
                    && (hidden || diagram != project(false)),
            );
            diagram
        } else {
            None
        };
        let consumed = match &diagram {
            Some(Block::Diagram(diagram)) => diagram
                .consumed_shape_ids()
                .iter()
                .map(String::as_str)
                .collect(),
            _ => std::collections::HashSet::new(),
        };
        let relationships = if readable || visibility.policy.includes_hidden() {
            part_relationships(ar, &path)?
        } else {
            HashMap::new()
        };
        let style = readable
            .then(|| style_cache.slide(ar, &path, &relationships))
            .transpose()?;
        let mut blocks = Vec::new();
        let mut title = None;
        if let Some(tree) = sroot.descendants().find(|n| is_el(n, P_NS, "spTree")) {
            let title_shape = readable
                .then(|| pptx_formatting::title_shape(&tree, visibility.policy.includes_hidden()))
                .flatten();
            if let Some(body) = title_shape.and_then(|shape| {
                child(&shape, P_NS, "txBody").or_else(|| child(&shape, A_NS, "txBody"))
            }) {
                let mut paragraphs = Vec::new();
                pptx_txbody(&body, &mut paragraphs)?;
                let caption = paragraphs
                    .iter()
                    .filter_map(|block| match block {
                        Block::Paragraph(text) => Some(text.trim()),
                        _ => None,
                    })
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !caption.is_empty() {
                    title = Some(format!("スライド {} — {}", idx + 1, caption));
                }
            }
            let slide = PptxSlideContent {
                consumed: &consumed,
                styles: style,
                title: title_shape
                    .filter(|_| title.is_some())
                    .map(|node| node.id()),
                path: &path,
                relationships: &relationships,
                dimensions,
                table_merge_budget: &table_merge_budget,
            };
            pptx_container(ar, &tree, &mut blocks, 0, hidden, visibility, &slide)?;
        }
        blocks.extend(diagram);
        if visibility.policy.includes_hidden() {
            if let Some(notes) = relationship_path(&relationships, &path, "notesSlide")? {
                let xml = part_text(ar, &notes)?;
                let notes_xml = parse_xml(&xml, &notes)?;
                let candidates = || {
                    notes_xml
                        .descendants()
                        .filter(|node| is_el(node, P_NS, "sp"))
                };
                let body = candidates()
                    .find(|shape| {
                        shape.descendants().any(|node| {
                            is_el(&node, P_NS, "ph") && node.attribute("type") == Some("body")
                        })
                    })
                    .or_else(|| {
                        candidates()
                            .find(|shape| !shape.descendants().any(|node| is_el(&node, P_NS, "ph")))
                    });
                if let Some(notes_body) = body.and_then(|shape| child(&shape, P_NS, "txBody")) {
                    let mut notes_text = Vec::new();
                    pptx_txbody(&notes_body, &mut notes_text)?;
                    if notes_text.iter().any(
                        |block| matches!(block, Block::Paragraph(text) if !text.trim().is_empty()),
                    ) {
                        visibility.included(true);
                        blocks.push(Block::Paragraph("Speaker notes".into()));
                        blocks.extend(notes_text);
                    }
                }
            }
        }
        sections.push(Section {
            title: title.or_else(|| Some(format!("Slide {}", idx + 1))),
            blocks,
        });
    }
    Ok(sections)
}

fn part_rels_path(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, name)) => format!("{dir}/_rels/{name}.rels"),
        None => format!("_rels/{path}.rels"),
    }
}

fn part_relationships<R: Read + Seek>(
    ar: &mut Archive<R>,
    path: &str,
) -> Result<HashMap<String, Rel>, BoxError> {
    let rel_path = part_rels_path(path);
    match ar.try_part(&rel_path)? {
        Some(bytes) => parse_rels(bytes, &rel_path),
        None => Ok(HashMap::new()),
    }
}

fn relationship_path(
    rels: &HashMap<String, Rel>,
    source: &str,
    kind: &str,
) -> Result<Option<String>, BoxError> {
    let mut matches = rels.values().filter(|rel| rel.is_type(kind));
    let relationship = matches.next();
    if matches.next().is_some() {
        return Err(format!("'{source}' has duplicate {kind} relationships.").into());
    }
    relationship
        .map(|rel| resolve_part(source, rel))
        .transpose()
}

fn slide_picture<R: Read + Seek>(
    ar: &mut Archive<R>,
    owner: &str,
    rel: Option<&Rel>,
) -> Result<Option<layout::Asset>, BoxError> {
    let Some(rel) = rel.filter(|rel| !rel.external && rel.is_type("image")) else {
        return Ok(None);
    };
    small_binary_part(ar, owner, rel, layout::MAX_PICTURE_BYTES)
        .map(|value| value.map(layout::Asset::Picture))
}

fn model_3d_part<R: Read + Seek>(
    ar: &mut Archive<R>,
    owner: &str,
    rel: Option<&Rel>,
) -> Result<Option<layout::Asset>, BoxError> {
    const MODEL_REL: &str = "http://schemas.microsoft.com/office/2017/06/relationships/model3d";
    let Some(rel) = rel.filter(|rel| !rel.external && rel.kind == MODEL_REL) else {
        return Ok(None);
    };
    small_binary_part(ar, owner, rel, layout::MAX_MODEL_BYTES)
        .map(|value| value.map(layout::Asset::Model3d))
}

fn small_binary_part<R: Read + Seek>(
    ar: &mut Archive<R>,
    owner: &str,
    rel: &Rel,
    max: usize,
) -> Result<Option<Vec<u8>>, BoxError> {
    let path = resolve_part(owner, rel)?;
    let mut file = match ar.zip.by_name(&path) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let max = max as u64;
    if !file.is_file() || file.is_symlink() || file.encrypted() || file.size() > max {
        return Ok(None);
    }
    let mut data = Vec::new();
    crate::cancellation::reading((&mut file).take(max + 1)).read_to_end(&mut data)?;
    ar.total = ar.total.saturating_add(data.len() as u64);
    if ar.total > MAX_TOTAL_BYTES {
        return Err("archive decompressed size exceeds limit".into());
    }
    Ok((data.len() as u64 <= max).then_some(data))
}

fn slide_diagram<R: Read + Seek>(
    ar: &mut Archive<R>,
    owner: &str,
    rel: Option<&Rel>,
) -> Result<Option<layout::Asset>, BoxError> {
    const DRAWING_REL: &str =
        "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing";
    let Some(rel) = rel.filter(|rel| !rel.external && rel.is_type("diagramData")) else {
        return Ok(None);
    };
    let data_path = resolve_part(owner, rel)?;
    let Some(data) = ar.try_part(&data_path)? else {
        return Ok(None);
    };
    if data.len() > 16 << 20 {
        return Err("SmartArt diagram data exceeds the drawing XML limit.".into());
    }
    let Ok(data) = String::from_utf8(data) else {
        return Ok(None);
    };
    let Ok(data) = parse_xml(&data, &data_path) else {
        return Ok(None);
    };
    if !is_el(&data.root_element(), layout::DIAGRAM_NS, "dataModel") {
        return Ok(None);
    }
    let mut extensions = data
        .root_element()
        .descendants()
        .filter(|element| is_el(element, &[layout::DIAGRAM_DRAWING_NS], "dataModelExt"));
    let ext = extensions.next();
    if extensions.next().is_some() {
        return Ok(None);
    }
    let rels = part_relationships(ar, &data_path)?;
    let supported = |rel: &&Rel| !rel.external && rel.kind == DRAWING_REL;
    let drawing = if let Some(ext) = ext {
        ext.attribute("relId")
            .and_then(|id| rels.get(id))
            .filter(supported)
    } else {
        let mut candidates = rels.values().filter(supported);
        let drawing = candidates.next();
        if candidates.next().is_some() {
            return Ok(None);
        }
        drawing
    };
    let Some(rel) = drawing else { return Ok(None) };
    let part = resolve_part(&data_path, rel)?;
    let Some(bytes) = ar.try_part(&part)? else {
        return Ok(None);
    };
    Ok(String::from_utf8(bytes)
        .ok()
        .map(|xml| layout::Asset::SmartArt { part, xml }))
}

fn slide_diagram_model<R: Read + Seek>(
    ar: &mut Archive<R>,
    owner: &str,
    data: Option<&Rel>,
    definition: Option<&Rel>,
) -> Result<Option<layout::Asset>, BoxError> {
    let Some(data) = data.filter(|rel| !rel.external && rel.is_type("diagramData")) else {
        return Ok(None);
    };
    let Some(definition) = definition.filter(|rel| !rel.external && rel.is_type("diagramLayout"))
    else {
        return Ok(None);
    };
    let data = resolve_part(owner, data)?;
    let definition = resolve_part(owner, definition)?;
    let Some(data) = ar
        .try_part(&data)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return Ok(None);
    };
    let Some(layout) = ar
        .try_part(&definition)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return Ok(None);
    };
    Ok(Some(layout::Asset::SmartArtModel { data, layout }))
}

fn cache_layout_parts<R: Read + Seek>(
    ar: &mut Archive<R>,
    cache: &mut HashMap<String, String>,
    paths: impl IntoIterator<Item = String>,
) -> Result<(), BoxError> {
    for path in paths {
        if !cache.contains_key(&path) {
            cache.insert(path.clone(), part_text(ar, &path)?);
        }
    }
    Ok(())
}

pub(crate) fn slide_layouts<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
) -> Result<Vec<SlideLayout>, BoxError> {
    let mut ar = Archive { zip, total: 0 };
    let presentation = part_text(&mut ar, PRESENTATION)?;
    let doc = parse_xml(&presentation, PRESENTATION)?;
    let root = doc.root_element();
    let size =
        child(&root, P_NS, "sldSz").ok_or("Presentation is missing its slide dimensions.")?;
    let dimension = |key| {
        size.attribute(key)
            .and_then(|item| item.parse::<i64>().ok())
            .ok_or("Invalid presentation slide dimensions.")
    };
    let (width, height) = (dimension("cx")?, dimension("cy")?);
    let mut result = Vec::new();
    let mut remaining = 48 << 20;
    let mut templates = HashMap::new();
    for (index, path) in pptx_slide_parts(&mut ar, &root)?.into_iter().enumerate() {
        let text = part_text(&mut ar, &path)?;
        let slide = parse_xml(&text, &path)?;
        if matches!(slide.root_element().attribute("show"), Some("0" | "false")) {
            continue;
        }
        let rels = part_relationships(&mut ar, &path)?;
        let layout_path = relationship_path(&rels, &path, "slideLayout")?;
        let layout_rels = layout_path
            .as_deref()
            .map(|path| part_relationships(&mut ar, path))
            .transpose()?;
        let master_path = layout_path
            .as_deref()
            .zip(layout_rels.as_ref())
            .map(|(path, rels)| relationship_path(rels, path, "slideMaster"))
            .transpose()?
            .flatten();
        let master_rels = master_path
            .as_deref()
            .map(|path| part_relationships(&mut ar, path))
            .transpose()?;
        let owners = [
            master_path.as_deref().zip(master_rels.as_ref()),
            layout_path.as_deref().zip(layout_rels.as_ref()),
            Some((path.as_str(), &rels)),
        ];
        let mut theme = None;
        let mut theme_overrides = Vec::new();
        for (owner, relationships) in owners.into_iter().flatten() {
            if let Some(path) = relationship_path(relationships, owner, "theme")? {
                theme = Some(path);
            }
            if let Some(path) = relationship_path(relationships, owner, "themeOverride")? {
                theme_overrides.push(path);
            }
        }
        cache_layout_parts(
            &mut ar,
            &mut templates,
            layout_path
                .iter()
                .chain(master_path.iter())
                .chain(theme.iter())
                .chain(theme_overrides.iter())
                .cloned(),
        )?;
        let template = |path: Option<&str>| {
            path.and_then(|path| templates.get(path))
                .map(String::as_str)
        };
        let override_xml: Vec<_> = theme_overrides
            .iter()
            .filter_map(|name| template(Some(name)))
            .collect();
        let svg = layout::render_slide_layout_with_assets(
            &text,
            width,
            height,
            layout::LayoutParts {
                slide_layout: template(layout_path.as_deref()),
                slide_master: template(master_path.as_deref()),
                theme: template(theme.as_deref()),
                theme_overrides: &override_xml,
            },
            |request| match request {
                layout::AssetRequest::Chart(id) => {
                    let rel = rels
                        .get(id)
                        .filter(|rel| rel.is_type("chart"))
                        .ok_or_else(|| {
                            format!("Slide part '{path}' has no chart relationship '{id}'.")
                        })?;
                    let chart = resolve_part(&path, rel)?;
                    part_text(&mut ar, &chart).map(|xml| Some(layout::Asset::Chart(xml)))
                }
                layout::AssetRequest::Picture {
                    relationship,
                    owner,
                } => {
                    if let Some(owner) = owner {
                        let rels = part_relationships(&mut ar, owner)?;
                        slide_picture(&mut ar, owner, rels.get(relationship))
                    } else {
                        slide_picture(&mut ar, &path, rels.get(relationship))
                    }
                }
                layout::AssetRequest::SmartArt(id) => slide_diagram(&mut ar, &path, rels.get(id)),
                layout::AssetRequest::Model3d(id) => model_3d_part(&mut ar, &path, rels.get(id)),
                layout::AssetRequest::SmartArtModel { data, layout } => {
                    slide_diagram_model(&mut ar, &path, rels.get(data), rels.get(layout))
                }
            },
        )?;
        if svg.len() > remaining {
            return Err("Presentation layout exceeds the output size limit.".into());
        }
        remaining -= svg.len();
        result.push(SlideLayout {
            slide_number: index + 1,
            svg,
        });
    }
    Ok(result)
}

pub(crate) fn source_slides<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
) -> Result<Vec<String>, BoxError> {
    let mut ar = Archive { zip, total: 0 };
    let presentation = part_text(&mut ar, PRESENTATION)?;
    let doc = parse_xml(&presentation, PRESENTATION)?;
    pptx_slide_parts(&mut ar, &doc.root_element())
}

fn workbook_sheets<R: Read + Seek>(
    ar: &mut Archive<R>,
) -> Result<Vec<(String, bool, String)>, BoxError> {
    let text = part_text(ar, "xl/workbook.xml")?;
    let doc = parse_xml(&text, "xl/workbook.xml")?;
    let rels = read_rels(ar, "xl/_rels/workbook.xml.rels")?;
    workbook_sheet_parts(&doc.root_element(), &rels)
}

fn workbook_sheet_parts(
    workbook: &Node<'_, '_>,
    rels: &HashMap<String, Rel>,
) -> Result<Vec<(String, bool, String)>, BoxError> {
    if !is_el(workbook, S_NS, "workbook") {
        return Err("Invalid workbook root.".into());
    }
    let sheets = child(workbook, S_NS, "sheets").ok_or("Workbook has no sheet list.")?;
    sheets
        .children()
        .filter(|n| is_el(n, S_NS, "sheet"))
        .map(|sheet| {
            let name = sheet.attribute("name").ok_or("A worksheet has no name.")?;
            let hidden = matches!(sheet.attribute("state"), Some("hidden" | "veryHidden"));
            let id = rid(&sheet).ok_or("A worksheet has no relationship ID.")?;
            let link = rels
                .get(id)
                .filter(|rel| rel.is_type("worksheet"))
                .ok_or_else(|| format!("No worksheet relationship '{id}'."))?;
            Ok((
                name.to_owned(),
                hidden,
                resolve_part("xl/workbook.xml", link)?,
            ))
        })
        .collect()
}

pub(crate) fn source_sheet_names<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
) -> Result<serde_json::Value, BoxError> {
    let mut ar = Archive { zip, total: 0 };
    Ok(serde_json::Value::Array(workbook_sheets(&mut ar)?.into_iter().map(|(name, hidden, part)| {
        serde_json::json!({ "name": name, "hidden": hidden, "part": part })
    }).collect()))
}

fn xlsx_row_hidden(row: &roxmltree::Node<'_, '_>) -> bool {
    matches!(row.attribute("hidden").map(str::trim), Some("1" | "true"))
        || row
            .attribute("ht")
            .and_then(|height| height.trim().parse::<f64>().ok())
            == Some(0.0)
}

pub(crate) fn source_sheet<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
    name: &str,
    a1: Option<&str>,
) -> Result<serde_json::Value, BoxError> {
    use serde_json::json;
    let mut ar = Archive { zip, total: 0 };
    let (_, hidden, path) = workbook_sheets(&mut ar)?
        .into_iter()
        .find(|(sheet, _, _)| sheet == name)
        .ok_or_else(|| format!("No worksheet named '{name}'."))?;
    let range = a1
        .map(|address| {
            let (start, end) = address.split_once(':').unwrap_or((address, address));
            let (r0, c0) =
                cell_ref(&start.to_ascii_uppercase()).ok_or("Invalid A1 range start.")?;
            let (r1, c1) = cell_ref(&end.to_ascii_uppercase()).ok_or("Invalid A1 range end.")?;
            if r0 > r1 || c0 > c1 || r1 >= MAX_SHEET_ROWS || c1 >= MAX_SHEET_COLS {
                return Err("Invalid A1 range bounds.");
            }
            Ok((r0..=r1, c0..=c1))
        })
        .transpose()?;
    let shared = read_shared_strings(&mut ar)?;
    let text = part_text(&mut ar, &path)?;
    let doc = parse_xml(&text, &path)?;
    let root = doc.root_element();
    let data = child(&root, S_NS, "sheetData").ok_or("Worksheet has no cell data.")?;
    let cols = hidden_columns(&root)?;
    let mut cells = Vec::new();
    let mut truncated = false;
    let mut remaining = 512 << 10;
    let mut next_row = 0;
    'rows: for row in data.children().filter(|n| is_el(n, S_NS, "row")) {
        crate::cancellation::checkpoint()?;
        let r = match row.attribute("r") {
            Some(index) => index
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .ok_or("Invalid row reference.")?,
            None => next_row,
        };
        if !(next_row..MAX_SHEET_ROWS).contains(&r) {
            return Err("Invalid worksheet row order.".into());
        }
        next_row = r + 1;
        let hidden_row = xlsx_row_hidden(&row);
        if range.as_ref().is_some_and(|(rows, _)| !rows.contains(&r)) {
            continue;
        }
        let mut next_col = 0;
        for cell in row.children().filter(|n| is_el(n, S_NS, "c")) {
            let c = match cell.attribute("r") {
                Some(address) => match cell_ref(address) {
                    Some((rr, col)) if r == rr => col,
                    _ => return Err("Invalid cell reference.".into()),
                },
                None => next_col,
            };
            if !(next_col..MAX_SHEET_COLS).contains(&c) {
                return Err("Invalid worksheet cell order.".into());
            }
            next_col = c + 1;
            if range.as_ref().is_some_and(|(_, cols)| !cols.contains(&c)) {
                continue;
            }
            let formula = child(&cell, S_NS, "f").and_then(|f| f.text());
            let mut cell_budget = MAX_TOTAL_TEXT;
            let value = xlsx_cell_text(&cell, &shared, &mut cell_budget)?;
            if value.is_empty() && formula.is_none() {
                continue;
            }
            let size = value.len() + formula.map_or(0, str::len);
            if cells.len() >= 2_000 || size > remaining {
                truncated = true;
                break 'rows;
            }
            remaining -= size;
            cells.push(json!({
                "address": cell_address(r, c), "value": value, "formula": formula,
                "hidden_row": hidden_row, "hidden_column": cols[c],
            }));
        }
    }
    Ok(
        json!({"sheet": name, "range": a1, "part": path, "hidden_sheet": hidden, "cells": cells, "truncated": truncated}),
    )
}

pub(crate) fn cell_address(row: usize, mut column: usize) -> String {
    let mut name = Vec::with_capacity(3);
    loop {
        name.push(char::from(b'A' + (column % 26) as u8));
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    let mut address = name.into_iter().rev().collect::<String>();
    address.push_str(&(row + 1).to_string());
    address
}

fn col_to_index(s: &str) -> Option<usize> {
    let mut n: usize = 0;
    for b in s.bytes() {
        if !b.is_ascii_uppercase() {
            return None;
        }
        n = n.checked_mul(26)?.checked_add(usize::from(b - b'A') + 1)?;
    }
    n.checked_sub(1)
}

pub(crate) fn cell_ref(r: &str) -> Option<(usize, usize)> {
    let digits_start = r.bytes().position(|b| b.is_ascii_digit())?;
    let (col, row) = r.split_at(digits_start);
    if col.is_empty() || row.is_empty() || !row.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((
        row.parse::<usize>().ok()?.checked_sub(1)?,
        col_to_index(col)?,
    ))
}

fn read_shared_strings<R: Read + Seek>(ar: &mut Archive<R>) -> Result<Vec<String>, BoxError> {
    let Some(bytes) = ar.try_part("xl/sharedStrings.xml")? else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| format!("'xl/sharedStrings.xml' is not valid UTF-8: {e}"))?;
    let doc = parse_xml(&text, "xl/sharedStrings.xml")?;
    let mut out = Vec::new();
    for si in doc
        .root_element()
        .children()
        .filter(|n| is_el(n, S_NS, "si"))
    {
        out.push(xlsx_rich_text(&si)?);
    }
    Ok(out)
}

fn xlsx_rich_text(element: &Node) -> Result<String, BoxError> {
    let mut text = String::new();
    for item in element.children().filter(|n| in_ns(n, S_NS)) {
        let value = match item.tag_name().name() {
            "t" => item.text(),
            "r" => child(&item, S_NS, "t").and_then(|n| n.text()),
            _ => None,
        };
        if let Some(value) = value {
            push_capped(&mut text, value)?;
        }
    }
    Ok(text)
}

fn take_budget(budget: &mut usize, n: usize) -> Result<(), BoxError> {
    if n > *budget {
        return Err("extracted text exceeds aggregate output limit".into());
    }
    *budget -= n;
    Ok(())
}

fn xlsx_cell_text(c: &Node, shared: &[String], budget: &mut usize) -> Result<String, BoxError> {
    // Formula safety: only the existing cached value (<v>) or inline string
    // is displayed; <f> formula text is never evaluated or shown.
    match c.attribute("t") {
        Some("s") => {
            let idx: usize = child(c, S_NS, "v")
                .and_then(|v| v.text())
                .ok_or("shared-string cell without cached value")?
                .trim()
                .parse()
                .map_err(|_| "shared-string cell index is not a number")?;
            let s = shared
                .get(idx)
                .ok_or_else(|| format!("shared-string index {idx} out of range"))?;
            take_budget(budget, s.len())?;
            Ok(s.clone())
        }
        Some("inlineStr") => {
            let s =
                child(c, S_NS, "is").map_or_else(|| Ok(String::new()), |n| xlsx_rich_text(&n))?;
            take_budget(budget, s.len())?;
            Ok(s)
        }
        _ => {
            let s = child(c, S_NS, "v")
                .and_then(|v| v.text())
                .unwrap_or("")
                .to_string();
            take_budget(budget, s.len())?;
            Ok(s)
        }
    }
}

fn hidden_columns(root: &Node) -> Result<Vec<bool>, BoxError> {
    let mut changes = vec![0i32; MAX_SHEET_COLS + 1];
    for cols in root.children().filter(|n| is_el(n, S_NS, "cols")) {
        for col in cols.children().filter(|n| is_el(n, S_NS, "col")) {
            if !matches!(col.attribute("hidden").map(str::trim), Some("1" | "true")) {
                continue;
            }
            let lo = col.attribute("min").and_then(|v| v.parse::<usize>().ok());
            let hi = col.attribute("max").and_then(|v| v.parse::<usize>().ok());
            let (Some(lo), Some(hi)) = (lo, hi) else {
                return Err("invalid hidden column range".into());
            };
            if lo == 0 || hi < lo || hi > MAX_SHEET_COLS {
                return Err("invalid hidden column bounds".into());
            }
            changes[lo - 1] += 1;
            changes[hi] -= 1;
        }
    }
    Ok(changes
        .into_iter()
        .take(MAX_SHEET_COLS)
        .scan(0, |level, change| {
            *level += change;
            Some(*level > 0)
        })
        .collect())
}

fn has_blank_number_format_section(code: &str) -> bool {
    let mut chars = code.chars();
    let mut visible = false;
    while let Some(ch) = chars.next() {
        match ch {
            ';' => {
                if !visible {
                    return true;
                }
                visible = false;
            }
            '"' => {
                for literal in chars.by_ref().take_while(|ch| *ch != '"') {
                    visible |= !literal.is_whitespace();
                }
            }
            '_' => {
                chars.next(); // Reserve the width of the following character.
            }
            '\\' | '*' => {
                visible |= chars.next().is_some_and(|ch| !ch.is_whitespace());
            }
            '[' => {
                let Some((token, rest)) = chars.as_str().split_once(']') else {
                    return true;
                };
                // Elapsed-time placeholders produce a value. Colors,
                // conditions, and locale-only modifiers do not.
                visible |= matches!(
                    token,
                    "h" | "hh" | "m" | "mm" | "s" | "ss" | "H" | "HH" | "M" | "MM" | "S" | "SS"
                );
                visible |= token.strip_prefix('$').is_some_and(|currency| {
                    let symbol = currency.split('-').next().unwrap_or("");
                    !symbol.trim().is_empty()
                });
                chars = rest.chars();
            }
            literal => visible |= !literal.is_whitespace(),
        }
    }
    !visible
}

fn validate_visible_sheet_selection<'a>(
    names: impl Iterator<Item = &'a str>,
    selection: &std::collections::HashSet<String>,
) -> Result<(), BoxError> {
    if selection.is_empty() {
        return Ok(());
    }
    let mut matched = std::collections::HashSet::new();
    for name in names {
        let key = crate::sheet_key(name);
        if selection.contains(&key) && !matched.insert(key) {
            return Err("A requested worksheet name is ambiguous.".into());
        }
    }
    if matched.len() != selection.len() {
        return Err("A requested worksheet is unknown or hidden.".into());
    }
    Ok(())
}

fn read_xlsx_styles<R: Read + Seek>(
    ar: &mut Archive<R>,
    rels: &HashMap<String, Rel>,
) -> Result<SheetMasks, BoxError> {
    let Some((path, bytes)) = read_styles_part(ar, "xl/workbook.xml", rels, "xl/styles.xml")?
    else {
        return Ok(SheetMasks::default());
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("'{path}' is not valid UTF-8: {e}"))?;
    office_source::check_sheet_styles(&text, &path)
}

pub(crate) fn xlsx_has_blank_styles<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
) -> Result<bool, BoxError> {
    let mut ar = Archive { zip, total: 0 };
    let rels = read_rels(&mut ar, "xl/_rels/workbook.xml.rels")?;
    Ok(read_xlsx_styles(&mut ar, &rels)?.is_active())
}

pub(crate) struct XlsxSourceRow {
    pub(crate) index: usize,
    pub(crate) columns: Option<(usize, usize)>,
}

fn read_xlsx<R: Read + Seek>(
    ar: &mut Archive<R>,
    selection: &std::collections::HashSet<String>,
    visibility: &mut Visibility,
    options: ReadOptions,
    readable: bool,
    mut source_rows: Option<&mut Vec<Vec<XlsxSourceRow>>>,
) -> Result<Vec<Section>, BoxError> {
    let wb_bytes = ar.read_part("xl/workbook.xml")?;
    let wb_text = String::from_utf8(wb_bytes)
        .map_err(|e| format!("'xl/workbook.xml' is not valid UTF-8: {e}"))?;
    let wb = parse_xml(&wb_text, "xl/workbook.xml")?;
    let sheets = child(&wb.root_element(), S_NS, "sheets")
        .ok_or("xl/workbook.xml has no s:sheets element")?;
    let hidden_sheet =
        |node: &Node| matches!(node.attribute("state"), Some("hidden" | "veryHidden"));
    let include_hidden = visibility.policy.includes_hidden();
    let included_sheets = || {
        sheets
            .children()
            .filter(|node| is_el(node, S_NS, "sheet") && (include_hidden || !hidden_sheet(node)))
    };
    validate_visible_sheet_selection(
        included_sheets().filter_map(|sheet| sheet.attribute("name")),
        selection,
    )?;
    let rels = read_rels(ar, "xl/_rels/workbook.xml.rels")?;
    let masks = read_xlsx_styles(ar, &rels)?;
    let shared = read_shared_strings(ar)?;
    let mut budget = MAX_TOTAL_TEXT;
    let mut remaining_table_cells = MAX_SHEET_CELLS;
    let mut sections = Vec::new();
    for sh in included_sheets() {
        let name = sh.attribute("name").unwrap_or("").to_string();
        if !selection.is_empty() && !selection.contains(&crate::sheet_key(&name)) {
            continue;
        }
        let sheet_rid = rid(&sh).ok_or(format!("sheet '{name}' without r:id"))?;
        let rel = rels.get(sheet_rid).ok_or(format!(
            "workbook.xml.rels has no relationship '{sheet_rid}'"
        ))?;
        let path = resolve_part("xl/workbook.xml", rel)?;
        let sbytes = ar.read_part(&path)?;
        let stext =
            String::from_utf8(sbytes).map_err(|e| format!("'{path}' is not valid UTF-8: {e}"))?;
        let sdoc = parse_xml(&stext, &path)?;
        let root = sdoc.root_element();
        if !is_el(&root, S_NS, "worksheet") {
            return Err(format!("'{path}' has no worksheet element").into());
        }
        masks.check_worksheet(root)?;
        let hidden_cols = hidden_columns(&root)?;
        let data = child(&root, S_NS, "sheetData").ok_or("worksheet has no sheetData element")?;
        let mut grid = Vec::new();
        let mut projected_rows = Vec::new();
        let mut next_row = 0;
        let mut remaining_cells = remaining_table_cells;
        let mut width = 0;
        let sheet_is_hidden = hidden_sheet(&sh);
        for row in data.children().filter(|n| is_el(n, S_NS, "row")) {
            crate::cancellation::checkpoint()?;
            let ridx = match row.attribute("r") {
                Some(value) => value
                    .parse::<usize>()
                    .ok()
                    .and_then(|x| x.checked_sub(1))
                    .ok_or_else(|| format!("sheet '{name}': malformed row reference"))?,
                None => next_row,
            };
            if !(next_row..MAX_SHEET_ROWS).contains(&ridx) {
                return Err(format!(
                    "sheet '{name}': row references are out of order or beyond the cap"
                )
                .into());
            }
            next_row = ridx + 1;
            let row_is_hidden = sheet_is_hidden || xlsx_row_hidden(&row);
            if !visibility.includes(row_is_hidden) {
                continue;
            }
            let mut cells = Vec::new();
            let mut next_col = 0;
            for c in row.children().filter(|n| is_el(n, S_NS, "c")) {
                let cidx = match c.attribute("r") {
                    Some(value) => match cell_ref(value) {
                        Some((r, col)) if r == ridx => col,
                        _ => {
                            return Err(
                                format!("sheet '{name}': invalid cell reference '{value}'").into()
                            )
                        }
                    },
                    None => next_col,
                };
                if !(next_col..MAX_SHEET_COLS).contains(&cidx) {
                    return Err(format!(
                        "sheet '{name}': cell references are out of order or beyond the cap"
                    )
                    .into());
                }
                next_col = cidx + 1;
                let hidden = row_is_hidden || hidden_cols[cidx];
                if !visibility.includes(hidden) {
                    continue;
                }
                if remaining_cells == 0 {
                    return Err(format!("sheet '{name}': cell count beyond cap").into());
                }
                remaining_cells -= 1;
                let value = if let Some(replacement) = masks.replacement(&c)? {
                    take_budget(&mut budget, replacement.len())?;
                    replacement.to_owned()
                } else {
                    xlsx_cell_text(&c, &shared, &mut budget)?
                };
                visibility.included(hidden && !value.is_empty());
                cells.push((cidx, value));
                width = width.max(cidx + 1);
            }
            if let Some((first, _)) = cells.first() {
                if source_rows.is_some() {
                    let last = cells[cells.len() - 1].0;
                    projected_rows.push(XlsxSourceRow {
                        index: ridx,
                        columns: (last - *first + 1 == cells.len()).then_some((*first, last)),
                    });
                }
                grid.push(cells);
            }
        }
        let table_cells = grid.len().saturating_mul(width);
        if table_cells > remaining_table_cells {
            return Err(format!("sheet '{name}': workbook table expansion beyond cap").into());
        }
        remaining_table_cells -= table_cells;
        let rows: Vec<Vec<String>> = grid
            .into_iter()
            .map(|cells| {
                let mut row = vec![String::new(); width];
                for (i, value) in cells {
                    row[i] = value;
                }
                row
            })
            .collect();
        let mut blocks = Vec::new();
        if !rows.is_empty() {
            blocks.push(Block::Table(rows));
        }
        let draws = root
            .children()
            .filter(|node| readable && options.include_diagrams && is_el(node, S_NS, "drawing"));
        for drawing in draws {
            let rels = part_relationships(ar, &path)?;
            let id = rid(&drawing).ok_or("Worksheet drawing is missing its relationship ID.")?;
            let relation = rels
                .get(id)
                .filter(|rel| rel.is_type("drawing"))
                .ok_or("Worksheet drawing relationship is missing.")?;
            let drawing_part = resolve_part(&path, relation)?;
            let drawing_xml = part_text(ar, &drawing_part)?;
            let project = |include_hidden| {
                visual_inference::worksheet_drawing(
                    &stext,
                    &drawing_xml,
                    options.visual_inference,
                    include_hidden,
                )
            };
            let diagram = project(include_hidden)?;
            visibility.included(
                include_hidden
                    && visible_diagram(&diagram)
                    && (sheet_is_hidden || diagram != project(false)?),
            );
            blocks.extend(diagram);
        }
        sections.push(Section {
            title: Some(name),
            blocks,
        });
        if let Some(source_rows) = &mut source_rows {
            source_rows.push(projected_rows);
        }
    }
    Ok(sections)
}

/// Extract text from an OOXML package opened as a ZIP archive.
///
/// `format` selects the reader; `Format::Pdf` is unsupported here.
#[cfg(test)]
pub fn read<R: Read + Seek>(
    archive: zip::ZipArchive<R>,
    format: Format,
) -> Result<Vec<Section>, BoxError> {
    read_with_sheets(archive, format, &std::collections::HashSet::new())
}

#[cfg(test)]
pub(crate) fn read_with_sheets<R: Read + Seek>(
    archive: zip::ZipArchive<R>,
    format: Format,
    selection: &std::collections::HashSet<String>,
) -> Result<Vec<Section>, BoxError> {
    read_with_options(archive, format, selection, ReadOptions::default(), false)
        .map(|(sections, _, _)| sections)
}

fn visible_diagram(block: &Option<Block>) -> bool {
    matches!(block, Some(Block::Diagram(diagram)) if !diagram.mermaid().is_empty())
}

pub(crate) fn read_with_options<R: Read + Seek>(
    archive: zip::ZipArchive<R>,
    format: Format,
    selection: &std::collections::HashSet<String>,
    options: ReadOptions,
    readable: bool,
) -> Result<(Vec<Section>, usize, RevisionReport), BoxError> {
    let mut ar = Archive {
        zip: archive,
        total: 0,
    };
    let mut visibility = Visibility {
        policy: options.content_policy,
        hidden_items: 0,
    };
    let (sections, revisions) = match format {
        Format::Docx => read_docx(&mut ar, &mut visibility, options, readable),
        Format::Pptx => read_pptx(&mut ar, &mut visibility, options, readable)
            .map(|sections| (sections, RevisionReport::default())),
        Format::Xlsx => read_xlsx(&mut ar, selection, &mut visibility, options, readable, None)
            .map(|sections| (sections, RevisionReport::default())),
        Format::Pdf => Err("office::read does not support PDF input".into()),
    }?;
    Ok((sections, visibility.hidden_items, revisions))
}

pub(crate) fn read_xlsx_with_source_rows<R: Read + Seek>(
    archive: zip::ZipArchive<R>,
    selection: &std::collections::HashSet<String>,
    options: ReadOptions,
) -> Result<(crate::DocumentProjection, Vec<Vec<XlsxSourceRow>>), BoxError> {
    let mut ar = Archive {
        zip: archive,
        total: 0,
    };
    let mut visibility = Visibility {
        policy: options.content_policy,
        hidden_items: 0,
    };
    let mut rows = Vec::new();
    let sections = read_xlsx(
        &mut ar,
        selection,
        &mut visibility,
        options,
        true,
        Some(&mut rows),
    )?;
    Ok((
        crate::DocumentProjection {
            document: crate::Document {
                format: Format::Xlsx,
                sections,
            },
            hidden_items: visibility.hidden_items,
            revisions: RevisionReport::default(),
        },
        rows,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn read_parts(parts: &[(&str, &str)], f: Format) -> Result<Vec<Section>, BoxError> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, xml) in parts {
            w.start_file(*name, opt).unwrap();
            w.write_all(xml.as_bytes()).unwrap();
        }
        let data = w.finish().unwrap().into_inner();
        let ar = zip::ZipArchive::new(Cursor::new(data)).unwrap();
        read(ar, f)
    }

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
    const S: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main""#;
    const SR: &str =
        r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    const RELS: &str = r#"xmlns="http://schemas.openxmlformats.org/package/2006/relationships""#;
    const P: &str = r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;
    const A: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#;

    #[test]
    fn pptx_readable_repeats_only_the_source_cell_of_a_vertical_merge() {
        let cell = |attributes, text| {
            format!(r#"<a:tc {attributes}><a:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></a:txBody></a:tc>"#)
        };
        let xml = format!(
            r#"<a:tbl {A}><a:tr>{}{}{}</a:tr><a:tr>{}{}{}</a:tr><a:tr>{}{}{}</a:tr></a:tbl>"#,
            cell(r#"rowSpan="2" gridSpan="2""#, "Body"),
            cell(r#"rowSpan="2" hMerge="1""#, "Horizontal continuation"),
            cell("", "First"),
            cell(r#"vMerge="true" gridSpan="2""#, "Vertical continuation"),
            cell(r#"vMerge="1" hMerge="1""#, "Covered continuation"),
            cell("", "Second"),
            cell(r#"vMerge="1""#, "Outside the span"),
            cell("", "Middle"),
            cell("", "Third"),
        );
        let document = parse_xml(&xml, "PowerPoint merged table").unwrap();
        let read = |readable| {
            let mut blocks = Vec::new();
            pptx_table(
                &document.root_element(),
                &mut blocks,
                readable,
                &std::cell::Cell::new(MAX_PPTX_TABLE_MERGE_BYTES),
            )
            .unwrap();
            blocks
        };
        let table = |rows: [[&str; 3]; 3]| {
            vec![Block::Table(
                rows.into_iter()
                    .map(|row| row.into_iter().map(String::from).collect())
                    .collect(),
            )]
        };
        assert_eq!(
            read(true),
            table([
                ["Body", "", "First"],
                ["Body", "", "Second"],
                ["", "Middle", "Third"],
            ])
        );
        assert_eq!(
            read(false),
            table([
                ["Body", "Horizontal continuation", "First"],
                ["Vertical continuation", "Covered continuation", "Second"],
                ["Outside the span", "Middle", "Third"],
            ])
        );
        let combined_budget = std::cell::Cell::new("Body".len());
        let mut blocks = Vec::new();
        let table = document.root_element();
        pptx_table(&table, &mut blocks, true, &combined_budget).unwrap();
        assert!(pptx_table(&table, &mut blocks, true, &combined_budget).is_err());
        assert_eq!(blocks.len(), 1);
    }
    const RI: &str =
        r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

    fn docx(body: &str) -> Vec<Section> {
        let doc = format!(r#"<w:document {W}><w:body>{body}</w:body></w:document>"#);
        read_parts(&[("word/document.xml", &doc)], Format::Docx).unwrap()
    }

    #[test]
    fn docx_order_unicode_tabs_and_hidden() {
        let secs = docx(
            r#"<w:p><w:r><w:t>日本語</w:t></w:r><w:r><w:tab/><w:t>Tabbed</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>SCREEN</w:t></w:r></w:p>
<w:p><w:pPr><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:t>Visible with a hidden paragraph mark</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:vanish w:val="0"/></w:rPr><w:t>Visible</w:t></w:r></w:p>
<w:p><w:r><w:t>keep</w:t></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
<w:p><w:r><w:t>first</w:t></w:r><w:r><w:t>second</w:t></w:r></w:p>"#,
        );
        let text: String = secs[0]
            .blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(t) => t.clone() + "\n",
                _ => "#".to_string(),
            })
            .collect();
        assert!(text.starts_with("日本語\tTabbed\n"));
        assert!(!text.contains("SCREEN"));
        assert!(text.contains("Visible\n"));
        assert!(text.contains("Visible with a hidden paragraph mark"));
        assert!(text.contains("keep") && !text.contains("gone"));
        assert!(text.contains("firstsecond"));
    }

    #[test]
    fn docx_table_row_cell_order_and_deletions() {
        let secs = docx(
            r#"<w:tbl>
<w:tr><w:tc><w:p><w:r><w:t>A1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>A2</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:cellDel w:id="1" w:author="x" w:date="2020-01-01T00:00:00Z"/></w:tcPr><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:trPr><w:del w:id="2" w:author="x" w:date="2020-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:r><w:t>A3</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#,
        );
        assert_eq!(
            secs[0].blocks,
            vec![Block::Table(vec![
                vec!["A1".to_string(), "B1".to_string()],
                vec!["A2".to_string()],
            ])]
        );
    }

    #[test]
    fn docx_namespaced_vanish_style_and_malformed() {
        let doc = format!(
            r#"<w:document {W}><w:body>
<w:p><w:pPr><w:pStyle w:val="Hidden"/></w:pPr><w:r><w:t>Styled</w:t></w:r></w:p>
<w:p><w:r><w:t>Plain</w:t></w:r></w:p>
</w:body></w:document>"#
        );
        let styles = format!(
            r#"<w:styles {W}><w:style w:type="paragraph" w:styleId="Hidden"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"#
        );
        let secs = read_parts(
            &[("word/document.xml", &doc), ("word/styles.xml", &styles)],
            Format::Docx,
        )
        .unwrap();
        assert_eq!(secs[0].blocks, vec![Block::Paragraph("Plain".into())]);
        // Malformed XML must fail, never yield silent empty output.
        assert!(read_parts(&[("word/document.xml", "<w:document")], Format::Docx).is_err());
        // Missing part must fail with context.
        let err = read_parts(&[("word/styles.xml", "<x/>")], Format::Docx).unwrap_err();
        assert!(err.to_string().contains("word/document.xml"));
    }

    #[test]
    fn docx_uses_declared_styles_and_reads_nested_cell_content() {
        let doc = format!(
            r#"<w:document {W}><w:body>
<w:p><w:pPr><w:pStyle w:val="Hidden"/></w:pPr><w:r><w:t>Hidden</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc>
  <w:sdt><w:sdtContent><w:p><w:r><w:t>Content control</w:t></w:r></w:p></w:sdtContent></w:sdt>
  <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Nested</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:tc></w:tr></w:tbl>
</w:body></w:document>"#
        );
        let styles = format!(
            r#"<w:styles {W}><w:style w:type="paragraph" w:styleId="Hidden"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}><Relationship Id="st" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styleDefinitions.xml"/></Relationships>"#
        );
        let parts = [
            ("word/document.xml", doc.as_str()),
            ("word/_rels/document.xml.rels", rels.as_str()),
            ("word/styleDefinitions.xml", styles.as_str()),
        ];
        let sections = read_parts(&parts, Format::Docx).unwrap();
        assert_eq!(
            sections[0].blocks,
            [Block::Table(vec![vec!["Content control\nNested".into()]])]
        );
        assert!(read_parts(&parts[..2], Format::Docx).is_err());
    }

    #[test]
    fn xlsx_order_hidden_and_row_column_distinction() {
        let wb = format!(
            r#"<workbook {S} {SR}><sheets><sheet name="売上" sheetId="1" r:id="rId1"/><sheet name="Hid" sheetId="2" state="hidden" r:id="rId2"/></sheets></workbook>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#
        );
        let sheet = format!(
            r#"<worksheet {S}><cols><col min="2" max="2" hidden="1"/></cols><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><r><t>Item</t></r><rPh sb="0" eb="4"><t>Phonetic</t></rPh></is></c><c r="B1" t="inlineStr"><is><t>Secret</t></is></c><c r="C1" t="inlineStr"><is><t>Amount</t></is></c></row>
<row r="2"><c r="A2" t="s"><v>0</v></c><c r="C2"><f>SUM(A2:C2)</f><v>25</v></c></row>
<row r="3" hidden="1"><c r="A3" t="inlineStr"><is><t>HiddenRow</t></is></c></row>
</sheetData></worksheet>"#
        );
        let sst =
            format!(r#"<sst {S}><si><t>部品</t><rPh sb="0" eb="2"><t>ぶひん</t></rPh></si></sst>"#);
        let secs = read_parts(
            &[
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &rels),
                ("xl/worksheets/sheet1.xml", &sheet),
                ("xl/sharedStrings.xml", &sst),
            ],
            Format::Xlsx,
        )
        .unwrap();
        assert_eq!(secs.len(), 1);
        assert_eq!(secs[0].title.as_deref(), Some("売上"));
        assert_eq!(
            secs[0].blocks,
            vec![Block::Table(vec![
                vec!["Item".to_string(), String::new(), "Amount".to_string()],
                vec!["部品".to_string(), String::new(), "25".to_string()],
            ])]
        );
    }

    #[test]
    fn xlsx_refuses_visibility_settings_it_cannot_apply() {
        let wb = format!(
            r#"<workbook {S} {SR}><sheets><sheet name="s" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}>
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="customStyles.xml"/>
</Relationships>"#
        );
        let sheet = format!(
            r#"<worksheet {S}><sheetFormatPr defaultRowHeight="15" zeroHeight="1"/><sheetData><row r="1"><c r="A1"><v>17</v></c></row></sheetData></worksheet>"#
        );
        for (style_body, expected_error) in [
            (
                r#"<numFmts><numFmt numFmtId="164" formatCode=";;;"/></numFmts>"#,
                "can hide cell values",
            ),
            (
                r#"<numFmts><numFmt numFmtId="164" formatCode="&quot;&quot;;&quot;&quot;;&quot;&quot;;&quot;&quot;"/></numFmts>"#,
                "can hide cell values",
            ),
        ] {
            let styles = format!(r#"<styleSheet {S}>{style_body}</styleSheet>"#);
            let err = read_parts(
                &[
                    ("xl/workbook.xml", &wb),
                    ("xl/_rels/workbook.xml.rels", &rels),
                    ("xl/worksheets/sheet1.xml", &sheet),
                    ("xl/customStyles.xml", &styles),
                ],
                Format::Xlsx,
            )
            .unwrap_err();
            assert!(err.to_string().contains(expected_error), "{err}");
        }
    }

    #[test]
    fn xlsx_distinguishes_blank_sections_from_visible_literals_and_modifiers() {
        for hidden in ["", ";", "0;-0;;@", "[Red]\"\"", "_x", "0;\"\";0;@"] {
            assert!(has_blank_number_format_section(hidden), "{hidden}");
        }
        for visible in ["0;[Red]-0", "0\"; units\"", r"0\;", "[h]", "[$€-409]0"] {
            assert!(!has_blank_number_format_section(visible), "{visible}");
        }
    }

    #[test]
    fn xlsx_sparse_bounds_and_conflicting_refs() {
        let wb = format!(
            r#"<workbook {S} {SR}><sheets><sheet name="s" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/sheet1.xml"/></Relationships>"#
        );
        // One cell at a huge column: sparse storage must not expand to a
        // rows*width matrix and must fail closed past the cap.
        let wide = format!(
            r#"<worksheet {S}><sheetData><row r="1"><c r="BAAAA1"><v>1</v></c></row></sheetData></worksheet>"#
        );
        let err = read_parts(
            &[
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &rels),
                ("xl/worksheets/sheet1.xml", &wide),
            ],
            Format::Xlsx,
        )
        .unwrap_err();
        assert!(err.to_string().contains("cap"), "{err}");
        // Cell reference on the wrong row is malformed.
        let bad = format!(
            r#"<worksheet {S}><sheetData><row r="1"><c r="B2"><v>1</v></c></row></sheetData></worksheet>"#
        );
        assert!(read_parts(
            &[
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &rels),
                ("xl/worksheets/sheet1.xml", &bad)
            ],
            Format::Xlsx
        )
        .is_err());
        // Rows without r attributes are inferred monotonically; root-absolute
        // relationship target resolved from the ZIP root.
        let seq = format!(
            r#"<worksheet {S}><sheetData><row><c r="A1"><v>1</v></c></row><row><c><v>2</v></c></row></sheetData></worksheet>"#
        );
        let secs = read_parts(
            &[
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &rels),
                ("xl/worksheets/sheet1.xml", &seq),
            ],
            Format::Xlsx,
        )
        .unwrap();
        assert_eq!(
            secs[0].blocks,
            vec![Block::Table(vec![vec!["1".into()], vec!["2".into()]])]
        );
    }

    #[test]
    fn pptx_order_hidden_slide_table_and_absolute_rel() {
        let pres = format!(
            r#"<p:presentation {P} {RI}><p:sldIdLst><p:sldId id="259" r:id="rId2"/><p:sldId id="260" r:id="rId1"/><p:sldId id="261" r:id="rId3"/></p:sldIdLst></p:presentation>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="/ppt/slides/slide1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide3.xml"/></Relationships>"#
        );
        let s1 = format!(
            r#"<p:sld {P} {A}><p:cSld><p:spTree>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="t"/></p:nvSpPr><p:txBody><a:p><a:r><a:t>First 日本語</a:t></a:r><a:br/><a:fld id="example" type="slidenum"><a:t>3</a:t></a:fld></a:p></p:txBody></p:sp>
<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="g"/></p:nvGraphicFramePr><a:graphic><a:graphicData><a:tbl><a:tr><a:tc><a:txBody><a:p><a:r><a:t>Cell1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>Cell2</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>
</p:spTree></p:cSld></p:sld>"#
        );
        let s2 = format!(
            r#"<p:sld {P} {A}><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="t" hidden="1"/></p:nvSpPr><p:txBody><a:p><a:r><a:t>HiddenShape</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        );
        let s3 = format!(
            r#"<p:sld {P} {A} show="0"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="t"/></p:nvSpPr><p:txBody><a:p><a:r><a:t>HiddenSlide</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        );
        let secs = read_parts(
            &[
                ("ppt/presentation.xml", &pres),
                ("ppt/_rels/presentation.xml.rels", &rels),
                ("ppt/slides/slide1.xml", &s1),
                ("ppt/slides/slide2.xml", &s2),
                ("ppt/slides/slide3.xml", &s3),
            ],
            Format::Pptx,
        )
        .unwrap();
        assert_eq!(secs.len(), 2); // hidden slide skipped; sldIdLst order kept
        assert!(secs[0].blocks.is_empty()); // slide2: only a hidden shape
        assert_eq!(
            secs[1].blocks,
            vec![
                Block::Paragraph("First 日本語\n3".into()),
                Block::Table(vec![vec!["Cell1".into(), "Cell2".into()]])
            ]
        );
    }

    #[test]
    fn relationships_external_traversal_missing_and_dtd() {
        let wb = format!(
            r#"<workbook {S} {SR}><sheets><sheet name="s" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let sheet = format!(
            r#"<worksheet {S}><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
        );
        let external = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Target="http://evil/x.xml" TargetMode="External" Type="t"/></Relationships>"#
        );
        let traversal = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Target="../../win.ini" Type="t"/></Relationships>"#
        );
        let dup = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Target="worksheets/sheet1.xml" Type="t"/><Relationship Id="rId1" Target="worksheets/sheet1.xml" Type="t"/></Relationships>"#
        );
        fn parts<'a>(rels: &'a str, wb: &'a str, sheet: &'a str) -> Vec<(&'a str, &'a str)> {
            vec![
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", rels),
                ("xl/worksheets/sheet1.xml", sheet),
            ]
        }
        assert!(read_parts(&parts(&external, &wb, &sheet), Format::Xlsx).is_err());
        assert!(read_parts(&parts(&traversal, &wb, &sheet), Format::Xlsx).is_err());
        assert!(read_parts(&parts(&dup, &wb, &sheet), Format::Xlsx).is_err());
        // Missing relationship entry fails with context naming the id.
        let empty = format!(r#"<Relationships {RELS}></Relationships>"#);
        let err = read_parts(&parts(&empty, &wb, &sheet), Format::Xlsx).unwrap_err();
        assert!(err.to_string().contains("rId1"), "{err}");
        // DTD declarations are refused outright.
        let dtd = r#"<?xml version="1.0"?><!DOCTYPE w:document [<!ENTITY x "y">]><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>"#;
        assert!(read_parts(&[("word/document.xml", dtd)], Format::Docx).is_err());
        // Unsupported format fails closed.
        assert!(read_parts(&[("word/document.xml", "<x/>")], Format::Pdf).is_err());
    }

    #[test]
    fn content_boundary_and_deflate_unicode() {
        // Large Unicode content round-trips through deflated entries.
        let big = "あ".repeat(50_000);
        let secs = docx(&format!(r#"<w:p><w:r><w:t>{big}</w:t></w:r></w:p>"#));
        match &secs[0].blocks[0] {
            Block::Paragraph(t) => assert_eq!(t, &big),
            other => panic!("{other:?}"),
        }
        // Text beyond the per-string cap fails closed instead of truncating.
        let huge = "い".repeat(2_000_000);
        assert!(docx_err(&format!(r#"<w:p><w:r><w:t>{huge}</w:t></w:r></w:p>"#)).is_err());
    }

    fn docx_err(body: &str) -> Result<Vec<Section>, BoxError> {
        let doc = format!(r#"<w:document {W}><w:body>{body}</w:body></w:document>"#);
        read_parts(&[("word/document.xml", &doc)], Format::Docx)
    }

    #[test]
    fn default_hidden_rows_markdown_export_and_source_locator() {
        let wb = format!(
            r#"<workbook {S} {SR}><sheets><sheet name="s" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let rels = format!(
            r#"<Relationships {RELS}><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
        );
        let sheet = format!(
            r#"<worksheet {S}><sheetFormatPr defaultRowHeight="15" zeroHeight="1"/><sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="2" hidden="0"><c r="A2"><v>2</v></c></row><row r="3" hidden=" true "><c r="A3"><v>3</v></c></row><row r="4" ht="0.00" customHeight="1"><c r="A4"><v>4</v></c></row></sheetData></worksheet>"#
        );
        let parts = [
            ("xl/workbook.xml", wb.as_str()),
            ("xl/_rels/workbook.xml.rels", rels.as_str()),
            ("xl/worksheets/sheet1.xml", sheet.as_str()),
        ];
        let secs = read_parts(&parts, Format::Xlsx).unwrap();
        assert_eq!(
            secs[0].blocks,
            vec![Block::Table(vec![
                vec!["1".to_string()],
                vec!["2".to_string()]
            ])]
        );
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        let opt = SimpleFileOptions::default();
        for (name, data) in parts {
            w.start_file(name, opt).unwrap();
            w.write_all(data.as_bytes()).unwrap();
        }
        let archive = zip::ZipArchive::new(Cursor::new(w.finish().unwrap().into_inner())).unwrap();
        let seen = source_sheet(archive, "s", None).unwrap();
        let rows: Vec<(&str, bool)> = seen["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|cell| {
                (
                    cell["address"].as_str().unwrap(),
                    cell["hidden_row"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![("A1", false), ("A2", false), ("A3", true), ("A4", true)]
        );
    }
}
