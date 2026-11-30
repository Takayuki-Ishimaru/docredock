use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{Read, Seek, Write},
    ops::Range,
};

use roxmltree::{Document, Node, ParsingOptions};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    checked_relative_path, digest,
    editable_inline::{self, Replacement},
    hash_matches, hex_digest, invalid, read_bounded, read_json, Error, MAX_MEMBERS,
    MAX_METADATA_BYTES,
};

mod word_structure;

const DOCUMENT_XML: &str = "word/document.xml";
const MAX_EDITS: usize = 10_000;
const MAX_XML_NODES: u32 = 4_000_000;
pub(super) const PACKAGE_REL_NS: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships";
pub(super) const OFFICE_REL_NS: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];

pub(super) struct Edit {
    node_id: Option<String>,
    target: Target,
    old: String,
    replacements: Vec<Replacement>,
}

impl Edit {
    pub(super) fn describe(self) -> super::revision::Mutation {
        let part = self.target.part().to_owned();
        let (kind, before, after) = match self.target {
            Target::WordDelete { .. } => ("explicit_delete", Some(self.old), None),
            Target::WordInsertBefore { .. } | Target::WordAppend => {
                ("insert_node", None, Some(self.old))
            }
            Target::Word { .. } | Target::Slide { .. } => {
                let mut edited = self.old.clone();
                for replacement in self.replacements.iter().rev() {
                    edited.replace_range(replacement.bytes.clone(), &replacement.text);
                }
                ("replace_content", Some(self.old), Some(edited))
            }
        };
        super::revision::Mutation {
            id: self.node_id,
            part,
            kind,
            before,
            after,
        }
    }

    fn changes_structure(&self) -> bool {
        matches!(
            self.target,
            Target::WordDelete { .. } | Target::WordInsertBefore { .. } | Target::WordAppend
        )
    }
}

enum Target {
    Word {
        slice: Range<usize>,
        slice_hash: String,
    },
    Slide {
        part: String,
        shape_id: u32,
    },
    WordDelete {
        slice: Range<usize>,
        slice_hash: String,
    },
    WordInsertBefore {
        slice: Range<usize>,
        slice_hash: String,
    },
    WordAppend,
}

impl Target {
    fn part(&self) -> &str {
        match self {
            Self::Word { .. }
            | Self::WordDelete { .. }
            | Self::WordInsertBefore { .. }
            | Self::WordAppend => DOCUMENT_XML,
            Self::Slide { part, .. } => part,
        }
    }
}

struct MarkdownEdit {
    body: Range<usize>,
    end_of_line_units: usize,
    baseline: String,
    edit: Edit,
}

pub(super) fn plan(
    markdown_bytes: &[u8],
    graph: &Value,
    projection_map: &[u8],
    baseline_hash: &Value,
    format: &str,
) -> Result<Vec<Edit>, Error> {
    let markdown =
        std::str::from_utf8(markdown_bytes).map_err(|error| invalid(error.to_string()))?;
    if format == "docx" {
        if let Ok(Some(edits)) =
            word_structure::plan(markdown, graph, projection_map, baseline_hash)
        {
            return Ok(edits);
        }
    }
    let mut nodes = HashMap::new();
    if let Some(partitions) = graph["partitions"].as_array() {
        for partition in partitions {
            if let Some(partition_nodes) = partition["nodes"].as_array() {
                for node in partition_nodes {
                    if eligible_node(node, format) {
                        if let Some(id) = node["id"].as_str() {
                            nodes.insert(id, node);
                        }
                    }
                }
            }
        }
    }
    let mut changed = BTreeMap::new();
    let mut offset = 0;
    let mut marker = None;
    for line in markdown.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if let Some(parsed) = marker {
            let parsed: Marker<'_> = parsed;
            let id = parsed.id;
            if let Some(&node) = nodes.get(id) {
                if let Some(change) =
                    plan_line(node, format, parsed, body, offset, line.len() - body.len())
                {
                    if changed.len() == MAX_EDITS {
                        return Err(Error::Unsupported(
                            "The editable restore limit is 10000 paragraphs.",
                        ));
                    }
                    if changed.insert(id, change).is_some() {
                        return Err(unsupported_edits());
                    }
                }
            }
        }
        marker = editable_marker(body);
        offset += line.len();
    }
    if changed.is_empty() {
        return Err(unsupported_edits());
    }
    let ranges = edit_ranges(projection_map, &changed)?;
    let mut order: Vec<_> = changed.into_iter().collect();
    order.sort_unstable_by_key(|(_, edit)| edit.body.start);
    let mut preceding_end = 0;
    let mut baseline_units: usize = 0;
    let mut reconstruction = Sha256::new();
    let mut edits = Vec::with_capacity(order.len());
    for (id, change) in order {
        let old = &change.baseline;
        let preceding = &markdown[preceding_end..change.body.start];
        let start = baseline_units + preceding.encode_utf16().count();
        let end = start + old.encode_utf16().count();
        if ranges.get(id) != Some(&(start..end + change.end_of_line_units)) {
            return Err(unsupported_edits());
        }
        reconstruction.update(preceding);
        reconstruction.update(old);
        preceding_end = change.body.end;
        baseline_units = end;

        edits.push(change.edit);
    }
    reconstruction.update(&markdown[preceding_end..]);
    // Reversing the supported edits must reconstruct every original byte of
    // the projection. Changed markers, attributes, order or other blocks
    // invalidate the entire export.
    if !hash_matches(&hex_digest(&reconstruction.finalize()), baseline_hash) {
        return Err(unsupported_edits());
    }
    Ok(edits)
}

fn plan_line(
    node: &Value,
    format: &str,
    marker: Marker<'_>,
    body: &str,
    offset: usize,
    eol: usize,
) -> Option<MarkdownEdit> {
    let (baseline, rich) = editable_inline::baseline(&node["content"])?;
    if node["kind"].as_str()? != marker.kind || rich != marker.rich {
        return None;
    }
    let prefix = match format {
        "docx" => "",
        "pptx" => {
            let role = node["extensions"]["shape_role"].as_str().unwrap_or("");
            if role != marker.role.unwrap_or("") {
                return None;
            }
            match role {
                "title" | "centered-title" | "ctrtitle" => "### ",
                "subtitle" => "**Subtitle:** ",
                "body" => "- ",
                _ => "",
            }
        }
        _ => return None,
    };
    let (old, replacements) =
        editable_inline::replacements(&baseline, body.strip_prefix(prefix)?, rich)?;
    let target = match format {
        "docx" => {
            let slice = &node["raw_slice"];
            let start = value_usize(&slice["start_offset"])?;
            let end = value_usize(&slice["end_offset"]).filter(|&end| end > start)?;
            Target::Word {
                slice: start..end,
                slice_hash: slice["sha256"].as_str()?.to_owned(),
            }
        }
        "pptx" => {
            let source = &node["source"];
            let part = source["part_uri"].as_str()?.trim_start_matches('/');
            let number = part
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?;
            if number.is_empty() || !number.bytes().all(|ch| ch.is_ascii_digit()) {
                return None;
            }
            let locators = source["locators"].as_array()?;
            let mut ids = locators
                .iter()
                .filter(|locator| locator["kind"] == "shape_id");
            let shape_id = ids.next()?["value"].as_str()?;
            let numeric_id = shape_id.parse::<u32>().ok().filter(|&id| id > 0)?;
            if ids.next().is_some() || node["extensions"]["shape_id"].as_str() != Some(shape_id) {
                return None;
            }
            Target::Slide {
                part: part.to_owned(),
                shape_id: numeric_id,
            }
        }
        _ => return None,
    };
    Some(MarkdownEdit {
        body: offset..offset + body.len(),
        end_of_line_units: eol,
        baseline: format!("{prefix}{baseline}"),
        edit: Edit {
            node_id: Some(marker.id.to_owned()),
            target,
            old,
            replacements,
        },
    })
}

fn edit_ranges<'a>(
    projection_map: &[u8],
    changed: &BTreeMap<&'a str, MarkdownEdit>,
) -> Result<HashMap<&'a str, Range<usize>>, Error> {
    let text = std::str::from_utf8(projection_map).map_err(|error| invalid(error.to_string()))?;
    let mut ranges = HashMap::new();
    for line in text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let entry = read_json(line.as_bytes())?;
        let Some(id) = entry["node_id"].as_str() else {
            continue;
        };
        let Some((&id, _)) = changed.get_key_value(id) else {
            continue;
        };
        if entry["role"] != "primary_text" || entry["projection_block_id"] != id {
            return Err(unsupported_edits());
        }
        let range = &entry["markdown_range"];
        let start = value_usize(&range["start"]).ok_or_else(unsupported_edits)?;
        let end = value_usize(&range["length"])
            .and_then(|length| start.checked_add(length))
            .ok_or_else(unsupported_edits)?;
        if value_usize(&range["end"]) != Some(end) || ranges.insert(id, start..end).is_some() {
            return Err(unsupported_edits());
        }
    }
    Ok(ranges)
}

fn eligible_node(node: &Value, format: &str) -> bool {
    if node["layer"] != "body"
        || !matches!(
            node["content"]["$kind"].as_str(),
            Some("text" | "rich_text")
        )
    {
        return false;
    }
    match format {
        "docx" => {
            node["kind"] == "paragraph"
                && node["editability"] == "editable_in_place"
                && node["raw_slice"]["part_uri"] == "/word/document.xml"
                && node["raw_slice"]["kind"] == "xml_element"
        }
        "pptx" => {
            node["kind"] == "shape"
                && node["editability"] == "editable_with_constraints"
                && node["source"]["format"] == "pptx"
                && node["extensions"]["hidden_object"] == false
                && node["extensions"]["hidden_slide"] == false
        }
        _ => false,
    }
}

struct Marker<'a> {
    id: &'a str,
    kind: &'a str,
    role: Option<&'a str>,
    rich: bool,
}

fn editable_marker(line: &str) -> Option<Marker<'_>> {
    let mut id = None;
    let mut kind = None;
    let mut role = None;
    let mut rich = false;
    let mut editable = false;
    let marker = line.strip_prefix("<!--drmd:block ")?.strip_suffix("-->")?;
    for field in marker.split_ascii_whitespace() {
        if let Some((key, value)) = field.split_once('=') {
            match key {
                "id" => id = Some(value),
                "kind" => kind = Some(value),
                "role" => role = Some(value),
                "rich-text" => rich = value == "inline-v1",
                "operations" => editable = value.split(',').any(|op| op == "replace-text"),
                _ => (),
            }
        }
    }
    let kind = kind.filter(|kind| matches!(*kind, "paragraph" | "shape"))?;
    editable.then_some(Marker {
        id: id?,
        kind,
        role,
        rich,
    })
}

fn value_usize(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

fn unsupported_edits() -> Error {
    Error::Unsupported("These edits do not match the supported operations for verified Word paragraphs or PowerPoint text shapes.")
}

pub(super) struct Prepared {
    archive: zip::ZipArchive<File>,
    updated_xml: BTreeMap<String, String>,
    removed_part: Option<String>,
}

pub(super) fn open_unsigned_package(mut original: File) -> Result<zip::ZipArchive<File>, Error> {
    original.rewind()?;
    let count = zip::unstable::read::ZipIterable::try_new(&mut original, Default::default())
        .map_err(zip_error)?
        .len();
    if count > MAX_MEMBERS {
        return Err(invalid("The restore source has too many ZIP parts."));
    }
    let mut archive = zip::ZipArchive::new(original).map_err(zip_error)?;
    if archive.len() != count {
        return Err(invalid(
            "The restore source contains duplicate ZIP part names.",
        ));
    }
    validate_unsigned(&mut archive)?;
    Ok(archive)
}

pub(super) fn validate_unsigned<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(), Error> {
    let mut part_names = HashSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?;
        checked_relative_path(name.strip_suffix('/').unwrap_or(&name))?;
        if entry.is_symlink() || entry.encrypted() {
            return Err(unsupported_edits());
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("_xmlsignatures/")
            || lower.rsplit('/').next() == Some("vbaproject.bin")
        {
            return Err(Error::Unsupported(
                "Editable restore requires an unsigned Office package without VBA.",
            ));
        }
        if !part_names.insert(lower) {
            return Err(invalid("The Office package has ambiguous ZIP part names."));
        }
    }
    for name in ["[Content_Types].xml", "_rels/.rels"] {
        if archive.index_for_name(name).is_some() {
            let data = read_xml_part(archive, name)?;
            let metadata = parse_xml(&data)?;
            let unsigned = metadata
                .descendants()
                .filter(Node::is_element)
                .flat_map(|node| node.attributes())
                .filter(|attribute| matches!(attribute.name(), "ContentType" | "Type"))
                .all(|attribute| {
                    let lower = attribute.value().to_ascii_lowercase();
                    !lower.contains("digital-signature")
                        && !lower.contains("vbaproject")
                        && !lower.contains("macroenabled")
                });
            if !unsigned {
                return Err(Error::Unsupported(
                    "Editable restore requires an unsigned Office package without VBA.",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn supports_word_structure<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    word_structure::check_settings(archive).is_ok()
}

pub(super) fn supports_word_text<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    word_structure::check_text_settings(archive).is_ok()
}

pub(super) fn prepare(original: File, edits: Vec<Edit>) -> Result<Prepared, Error> {
    let mut archive = open_unsigned_package(original)?;
    if edits.iter().any(Edit::changes_structure) {
        word_structure::check_settings(&mut archive)?;
    }
    let mut parts = BTreeMap::<String, Vec<Edit>>::new();
    for edit in edits {
        parts
            .entry(edit.target.part().to_owned())
            .or_default()
            .push(edit);
    }
    let mut updated = BTreeMap::new();
    let mut output_limit = MAX_METADATA_BYTES;
    for (name, edits) in parts {
        let xml = read_xml_part(&mut archive, &name)?;
        let replacement = patch_part(&xml, &name, &edits)?;
        output_limit = output_limit
            .checked_sub(replacement.len() as u64)
            .ok_or_else(|| invalid("The edited XML exceeds the total restore size limit."))?;
        updated.insert(name, replacement);
    }
    Ok(Prepared::new(archive, updated))
}

impl Prepared {
    pub(super) fn new(
        archive: zip::ZipArchive<File>,
        updated_xml: BTreeMap<String, String>,
    ) -> Self {
        Self {
            archive,
            updated_xml,
            removed_part: None,
        }
    }

    pub(super) fn remove_part(&mut self, name: String) {
        self.removed_part = Some(name);
    }

    pub(super) fn changed_parts(&self) -> impl Iterator<Item = &str> {
        self.updated_xml
            .keys()
            .map(String::as_str)
            .chain(self.removed_part.as_deref())
    }

    pub(super) fn write(mut self, output: &mut File) -> Result<(), Error> {
        let mut writer = zip::ZipWriter::new(output);
        writer
            .set_raw_comment(self.archive.comment().into())
            .map_err(zip_error)?;
        for index in 0..self.archive.len() {
            let part = self.archive.by_index_raw(index).map_err(zip_error)?;
            if self.removed_part.as_deref().map(str::as_bytes) == Some(part.name_raw()) {
                self.removed_part = None;
                continue;
            }
            let updated = std::str::from_utf8(part.name_raw()).ok().and_then(|name| {
                self.updated_xml
                    .remove(name)
                    .map(|data| (name.to_owned(), data))
            });
            if let Some((name, xml)) = updated {
                writer.start_file(name, part.options()).map_err(zip_error)?;
                writer.write_all(xml.as_bytes())?;
            } else {
                writer.raw_copy_file(part).map_err(zip_error)?;
            }
        }
        if !self.updated_xml.is_empty() || self.removed_part.is_some() {
            return Err(invalid("An edited XML part was not written."));
        }
        writer.finish().map_err(zip_error)?;
        Ok(())
    }
}

fn read_xml_part<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
) -> Result<String, Error> {
    let entry = archive.by_name(part).map_err(zip_error)?;
    let size = entry.size();
    if size > MAX_METADATA_BYTES {
        return Err(invalid(
            "An Office XML part exceeds the restore size limit.",
        ));
    }
    let data = read_bounded(entry, size)?;
    if data.len() as u64 != size {
        return Err(invalid(
            "An Office XML part size does not match the archive.",
        ));
    }
    String::from_utf8(data).map_err(|error| invalid(error.to_string()))
}

pub(super) fn relationship_kind(kind: &str, name: &str) -> bool {
    kind.rsplit_once('/')
        .is_some_and(|(prefix, suffix)| OFFICE_REL_NS.contains(&prefix) && suffix == name)
}

pub(super) fn package_relationship<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
    kind: &str,
) -> Result<Option<String>, Error> {
    if archive.index_for_name(part).is_none() {
        return Ok(None);
    }
    let xml = read_xml_part(archive, part)?;
    let parsed = parse_xml(&xml)?;
    let root = parsed.root_element();
    if !root.has_tag_name((PACKAGE_REL_NS, "Relationships")) {
        return Err(unsupported_edits());
    }
    let mut found = None;
    for node in root.children().filter(Node::is_element) {
        if !node.has_tag_name((PACKAGE_REL_NS, "Relationship")) {
            return Err(unsupported_edits());
        }
        let ty = node.attribute("Type").ok_or_else(unsupported_edits)?;
        if relationship_kind(ty, kind) {
            let target = node.attribute("Target").ok_or_else(unsupported_edits)?;
            if !matches!(node.attribute("TargetMode"), None | Some("Internal"))
                || found.replace(target.to_owned()).is_some()
            {
                return Err(unsupported_edits());
            }
        }
    }
    Ok(found)
}

fn parse_xml(xml: &str) -> Result<Document<'_>, Error> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES,
            entity_resolver: None,
        },
    )
    .map_err(|error| invalid(error.to_string()))
}

fn patch_part(xml: &str, part: &str, edits: &[Edit]) -> Result<String, Error> {
    let parsed = parse_xml(xml)?;
    let mut spans = Vec::new();
    if part == DOCUMENT_XML {
        let root = parsed.root_element();
        if !word_element(root, "document") {
            return Err(unsupported_edits());
        }
        if edits.iter().any(Edit::changes_structure)
            && root
                .descendants()
                .any(|node| word_element(node, "documentProtection"))
        {
            return Err(unsupported_edits());
        }
        let body = root
            .children()
            .find(|node| word_element(*node, "body"))
            .ok_or_else(unsupported_edits)?;
        let mut pending = BTreeMap::new();
        let mut additions = Vec::new();
        let mut insertions = BTreeMap::<usize, Vec<&Edit>>::new();
        for edit in edits {
            let (slice, slice_hash) = match &edit.target {
                Target::Word { slice, slice_hash } | Target::WordDelete { slice, slice_hash } => {
                    (slice, slice_hash)
                }
                Target::WordAppend => {
                    additions.push(edit.old.as_str());
                    continue;
                }
                Target::WordInsertBefore { slice, .. } => {
                    insertions.entry(slice.start).or_default().push(edit);
                    continue;
                }
                _ => return Err(unsupported_edits()),
            };
            if pending
                .insert(slice.start, (slice, slice_hash, edit))
                .is_some()
            {
                return Err(invalid("Editable restore anchors overlap."));
            }
        }
        for paragraph in body.children().filter(|node| word_element(*node, "p")) {
            let range = paragraph.range();
            if let Some(inserted) = insertions.remove(&range.start) {
                let insertion = word_structure::insert_before(xml, paragraph, &inserted)?;
                spans.push(insertion);
            }
            let Some((slice, hash, edit)) = pending.remove(&range.start) else {
                continue;
            };
            if &range != slice || !digest(xml[range.clone()].as_bytes()).eq_ignore_ascii_case(hash)
            {
                return Err(invalid(
                    "A Word paragraph does not match its preserved source slice.",
                ));
            }
            patch_runs(xml, paragraph, TextKind::Word, edit, &mut spans)?;
            if matches!(edit.target, Target::WordDelete { .. }) {
                word_structure::check_deletion(paragraph)?;
                spans.push(ReplacementSpan {
                    range,
                    text: String::new(),
                });
            }
        }
        if !pending.is_empty() || !insertions.is_empty() {
            return Err(invalid(
                "A Word editable slice is missing from the original document.",
            ));
        }
        if !additions.is_empty() {
            word_structure::append_paragraphs(xml, body, &additions, &mut spans)?;
        }
    } else {
        let root = parsed.root_element();
        if !presentation_element(root, "sld") || flag(root.attribute("show")) == Some(false) {
            return Err(unsupported_edits());
        }
        let mut pending = HashMap::new();
        for edit in edits {
            let Target::Slide { shape_id, .. } = &edit.target else {
                return Err(unsupported_edits());
            };
            if pending.insert(*shape_id, edit).is_some() {
                return Err(invalid(
                    "Editable restore targets the same slide shape twice.",
                ));
            }
        }
        let mut identities = HashSet::new();
        for properties in root
            .descendants()
            .filter(|node| presentation_element(*node, "cNvPr"))
        {
            if let Some(id) = numeric_shape_id(properties).filter(|id| pending.contains_key(id)) {
                if !identities.insert(id) {
                    return Err(invalid(
                        "An editable shape ID is ambiguous within its slide.",
                    ));
                }
            }
        }
        for shape in root
            .descendants()
            .filter(|item| presentation_element(*item, "sp"))
        {
            let id = shape_properties(shape, "nvSpPr").and_then(numeric_shape_id);
            let Some(edit) = id.and_then(|id| pending.remove(&id)) else {
                continue;
            };
            let paragraph = slide_paragraph(shape).ok_or_else(unsupported_edits)?;
            patch_runs(xml, paragraph, TextKind::Slide, edit, &mut spans)?;
        }
        if !pending.is_empty() {
            return Err(invalid(
                "An editable slide shape is missing from the original presentation.",
            ));
        }
    }
    spans.sort_unstable_by_key(|span: &ReplacementSpan| span.range.start);
    let mut updated = String::with_capacity(xml.len());
    let mut previous = 0;
    for span in spans {
        if span.range.start < previous {
            return Err(invalid("Editable restore anchors overlap."));
        }
        updated.push_str(&xml[previous..span.range.start]);
        updated.push_str(&span.text);
        if updated.len() as u64 > MAX_METADATA_BYTES {
            return Err(invalid(
                "The edited Office XML exceeds the restore size limit.",
            ));
        }
        previous = span.range.end;
    }
    updated.push_str(&xml[previous..]);
    if updated.len() as u64 > MAX_METADATA_BYTES {
        return Err(invalid(
            "The edited Office XML exceeds the restore size limit.",
        ));
    }
    parse_xml(&updated)?;
    Ok(updated)
}

#[derive(Clone, Copy)]
enum TextKind {
    Word,
    Slide,
}

impl TextKind {
    fn element(self, node: Node, name: &str) -> bool {
        match self {
            Self::Word => word_element(node, name),
            Self::Slide => drawing_element(node, name),
        }
    }

    fn paragraph_property(self, node: Node) -> bool {
        self.element(node, "pPr") || matches!(self, Self::Slide) && self.element(node, "endParaRPr")
    }
}

struct TextRun<'a> {
    source: Range<usize>,
    projected: Range<usize>,
    text: &'a str,
    preserves_space: bool,
}

struct ReplacementSpan {
    range: Range<usize>,
    text: String,
}

fn patch_runs(
    xml: &str,
    paragraph: Node,
    kind: TextKind,
    edit: &Edit,
    spans: &mut Vec<ReplacementSpan>,
) -> Result<(), Error> {
    let mut runs = Vec::new();
    let mut total = 0;
    for run in paragraph
        .children()
        .filter(|node| node.is_element() && !kind.paragraph_property(*node))
    {
        if !kind.element(run, "r") {
            return Err(unsupported_edits());
        }
        if matches!(kind, TextKind::Word) && crate::office::explicitly_hidden_word_run(run) {
            continue;
        }
        for property in run.children().filter(|node| kind.element(*node, "rPr")) {
            if property.children().any(|node| {
                [
                    "vanish",
                    "webHidden",
                    "specVanish",
                    "rPrChange",
                    "hlinkClick",
                    "hlinkMouseOver",
                ]
                .iter()
                .any(|name| kind.element(node, name))
            }) {
                return Err(unsupported_edits());
            }
        }
        let mut children = run
            .children()
            .filter(|node| node.is_element() && !kind.element(*node, "rPr"));
        let text_element = children
            .next()
            .filter(|node| kind.element(*node, "t"))
            .ok_or_else(unsupported_edits)?;
        let mut inner = text_element.children();
        let value = inner
            .next()
            .filter(Node::is_text)
            .ok_or_else(unsupported_edits)?;
        if children.next().is_some() || inner.next().is_some() {
            return Err(unsupported_edits());
        }
        let text = value
            .text()
            .filter(|value| !value.is_empty())
            .ok_or_else(unsupported_edits)?;
        let source = value.range();
        if xml[source.clone()].contains('<') {
            // Reject source spans containing adjacent CDATA or any markup.
            return Err(unsupported_edits());
        }
        let projected = total..total + text.len();
        if edit.old.get(projected.clone()) != Some(text) {
            return Err(unsupported_edits());
        }
        total = projected.end;
        runs.push(TextRun {
            source,
            projected,
            text,
            preserves_space: text_element
                .attribute(("http://www.w3.org/XML/1998/namespace", "space"))
                == Some("preserve"),
        });
    }
    if total != edit.old.len() || runs.is_empty() {
        return Err(unsupported_edits());
    }

    let mut by_run = BTreeMap::<usize, Vec<(Range<usize>, &str)>>::new();
    for change in &edit.replacements {
        let first = runs.partition_point(|run| {
            if change.bytes.is_empty() && change.at_span_end {
                run.projected.end < change.bytes.start
            } else {
                run.projected.end <= change.bytes.start
            }
        });
        let last = if change.bytes.is_empty() {
            first
        } else {
            runs.partition_point(|run| run.projected.start < change.bytes.end)
                .saturating_sub(1)
        };
        let affected = runs.get(first..=last).ok_or_else(unsupported_edits)?;
        let preserve_boundaries = first != last;
        if preserve_boundaries
            && edit.old[change.bytes.clone()].chars().count() != change.text.chars().count()
        {
            return Err(unsupported_edits());
        }
        let mut cursor = 0;
        for (index, run) in (first..=last).zip(affected) {
            let start = change.bytes.start.max(run.projected.start) - run.projected.start;
            let end = change.bytes.end.min(run.projected.end) - run.projected.start;
            let part_end = if preserve_boundaries && index != last {
                cursor
                    + change.text[cursor..]
                        .chars()
                        .take(run.text[start..end].chars().count())
                        .map(char::len_utf8)
                        .sum::<usize>()
            } else {
                change.text.len()
            };
            by_run
                .entry(index)
                .or_default()
                .push((start..end, &change.text[cursor..part_end]));
            cursor = part_end;
        }
    }

    for (index, changes) in by_run {
        let run = &runs[index];
        let mut text = String::with_capacity(run.text.len());
        let mut previous = 0;
        for (range, replacement) in changes {
            if range.start < previous {
                return Err(invalid("Editable text spans overlap."));
            }
            text.push_str(&run.text[previous..range.start]);
            text.push_str(replacement);
            previous = range.end;
        }
        text.push_str(&run.text[previous..]);
        if text != run.text {
            if matches!(kind, TextKind::Word)
                && !run.preserves_space
                && (edge_space(&text) != edge_space(run.text))
            {
                return Err(unsupported_edits());
            }
            spans.push(ReplacementSpan {
                range: run.source.clone(),
                text: escape_xml(&text),
            });
        }
    }
    Ok(())
}

fn edge_space(text: &str) -> (&str, &str) {
    (
        &text[..text.len() - text.trim_start().len()],
        &text[text.trim_end().len()..],
    )
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '&' => escaped.push_str("&amp;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn slide_paragraph<'a, 'i>(shape: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    if flag(shape_properties(shape, "nvSpPr")?.attribute("hidden")) == Some(true) {
        return None;
    }
    // Only edit native shapes in the slide's connected shape tree. Reject
    // objects within fallback markup or inherited master/layout templates.
    let mut ancestors = shape.ancestors().skip(1);
    loop {
        let ancestor = ancestors.next()?;
        if presentation_element(ancestor, "spTree") {
            let common = ancestors.next()?;
            if !presentation_element(common, "cSld") {
                return None;
            }
            let slide = ancestors.next()?;
            if !presentation_element(slide, "sld")
                || slide.parent().is_none_or(|parent| !parent.is_root())
            {
                return None;
            }
            break;
        }
        if !presentation_element(ancestor, "grpSp")
            || flag(shape_properties(ancestor, "nvGrpSpPr")?.attribute("hidden")) == Some(true)
        {
            return None;
        }
    }
    let body = shape
        .children()
        .find(|node| presentation_element(*node, "txBody"))?;
    let mut paragraphs = body.children().filter(|node| drawing_element(*node, "p"));
    let paragraph = paragraphs.next()?;
    paragraphs.next().is_none().then_some(paragraph)
}

fn shape_properties<'a, 'i>(shape: Node<'a, 'i>, property: &str) -> Option<Node<'a, 'i>> {
    shape
        .children()
        .find(|node| presentation_element(*node, property))?
        .children()
        .find(|node| presentation_element(*node, "cNvPr"))
}

fn numeric_shape_id(properties: Node) -> Option<u32> {
    properties.attribute("id")?.trim().parse().ok()
}

fn flag(value: Option<&str>) -> Option<bool> {
    match value {
        Some("0" | "false") => Some(false),
        Some("1" | "true") => Some(true),
        _ => None,
    }
}

fn word_element(node: Node, name: &str) -> bool {
    namespaced(
        node,
        name,
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
        "http://purl.oclc.org/ooxml/wordprocessingml/main",
    )
}

fn drawing_element(node: Node, name: &str) -> bool {
    namespaced(
        node,
        name,
        "http://schemas.openxmlformats.org/drawingml/2006/main",
        "http://purl.oclc.org/ooxml/drawingml/main",
    )
}

fn presentation_element(node: Node, name: &str) -> bool {
    namespaced(
        node,
        name,
        "http://schemas.openxmlformats.org/presentationml/2006/main",
        "http://purl.oclc.org/ooxml/presentationml/main",
    )
}

fn namespaced(node: Node, name: &str, transitional: &str, strict: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|ns| ns == transitional || ns == strict)
}

fn zip_error(error: zip::result::ZipError) -> Error {
    invalid(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_two_edits_using_original_utf16_ranges() {
        let old_first = "音楽😀";
        let old_second = "次の段落";
        let first_marker = "<!--drmd:block id=first kind=paragraph operations=replace-text-->";
        let second_marker = "<!--drmd:block id=second kind=paragraph operations=replace-text-->";
        let baseline =
            format!("先頭😀\n{first_marker}\n{old_first}\n\n{second_marker}\n{old_second}\n");
        let edited = baseline
            .replace(old_first, "最初の変更")
            .replace(old_second, "あ😀");
        let graph = json!({"partitions": [{"nodes": [
            node("first", old_first, 50),
            node("second", old_second, 90)
        ]}]});
        let ranges = mapping("first", old_first, &baseline).to_string()
            + "\n"
            + &mapping("second", old_second, &baseline).to_string();
        let edits = plan(
            edited.as_bytes(),
            &graph,
            ranges.as_bytes(),
            &json!(digest(baseline.as_bytes())),
            "docx",
        )
        .unwrap();
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].replacements[0].text, "最初の変更");
        assert_eq!(edits[1].replacements[0].text, "あ😀");

        let incorrect_ranges = ranges.replace("\"start\":", "\"ignored_start\":");
        assert!(plan(
            edited.as_bytes(),
            &graph,
            incorrect_ranges.as_bytes(),
            &json!(digest(baseline.as_bytes())),
            "docx",
        )
        .is_err());
    }

    #[test]
    fn edits_two_word_style_spans_and_escapes_entities_without_rewriting_properties() {
        let paragraph = r#"<w:p><w:r><w:rPr><w:b/><w:color w:val="112233"/></w:rPr><w:t>Alpha</w:t></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>Beta &amp; more</w:t></w:r></w:p>"#;
        let xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{paragraph}</w:body></w:document>"#
        );
        let old_line = "**Alpha** _Beta &amp; more_";
        let new_line = "**修正済み 😀** _判断 &lt;必須&gt; &amp; 継続_";
        let marker =
            "<!--drmd:block id=first kind=paragraph operations=replace-text rich-text=inline-v1-->";
        let baseline = format!("{marker}\n{old_line}\n");
        let edited = baseline.replace(old_line, new_line);
        let mut rich = node("first", "", xml.find(paragraph).unwrap());
        rich["raw_slice"]["sha256"] = json!(digest(paragraph.as_bytes()));
        rich["raw_slice"]["end_offset"] = json!(xml.find(paragraph).unwrap() + paragraph.len());
        rich["content"] = json!({"$kind": "rich_text", "runs": [
            {"kind": "text", "text": "Alpha", "bold": true, "color": "112233"},
            {"kind": "text", "text": " "},
            {"kind": "text", "text": "Beta & more", "italic": true},
        ]});
        let graph = json!({"partitions": [{"nodes": [rich]}]});
        let range = mapping("first", old_line, &baseline).to_string();
        let hash = json!(digest(baseline.as_bytes()));
        let edits = plan(edited.as_bytes(), &graph, range.as_bytes(), &hash, "docx").unwrap();
        let patched = patch_part(&xml, DOCUMENT_XML, &edits).unwrap();
        assert_eq!(
            patched,
            xml.replace("Alpha", "修正済み 😀")
                .replace("Beta &amp; more", "判断 &lt;必須&gt; &amp; 継続")
        );
        let lost_format = edited.replace("**修正済み 😀**", "修正済み 😀");
        assert!(plan(
            lost_format.as_bytes(),
            &graph,
            range.as_bytes(),
            &hash,
            "docx"
        )
        .is_err());
    }

    #[test]
    fn restores_slide_title_by_shape_id_and_keeps_the_other_shape_byte_identical() {
        let title = "<p:sp><p:nvSpPr><p:cNvPr id=\"4\" name=\"Title\"/></p:nvSpPr><p:txBody><a:p><a:r><a:rPr lang=\"ja-JP\" sz=\"3200\"/><a:t>旧タイトル</a:t></a:r></a:p></p:txBody></p:sp>";
        let other = title.replace("id=\"4\"", "id=\"8\"");
        let xml = format!(
            r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>{title}{other}</p:spTree></p:cSld></p:sld>"#
        );
        let marker = "<!--drmd:block id=first kind=shape editability=shape-text operations=replace-text role=title-->";
        let old = "### 旧タイトル";
        let new = "### 新しいタイトル 😀";
        let baseline = format!("先頭😀\n{marker}\r\n{old}\n");
        let graph = json!({"partitions":[{"nodes":[{
            "id":"first", "kind":"shape", "layer":"body", "editability":"editable_with_constraints",
            "content":{"$kind":"text", "text":"旧タイトル"},
            "extensions":{"shape_id":"4", "shape_role":"title", "hidden_slide":false, "hidden_object":false},
            "source":{"format":"pptx", "part_uri":"ppt/slides/slide1.xml","locators":[{"kind":"shape_id","value":"4"}]}
        }]}]});
        let range = mapping("first", old, &baseline).to_string();
        let hash = json!(digest(baseline.as_bytes()));
        let edits = plan(
            baseline.replace(old, new).as_bytes(),
            &graph,
            range.as_bytes(),
            &hash,
            "pptx",
        )
        .unwrap();
        assert_eq!(
            patch_part(&xml, "ppt/slides/slide1.xml", &edits).unwrap(),
            xml.replacen("旧タイトル", "新しいタイトル 😀", 1)
        );
        let hidden = xml.replace("id=\"4\"", "id=\"4\" hidden=\"1\"");
        assert!(patch_part(&hidden, "ppt/slides/slide1.xml", &edits).is_err());
        assert!(patch_part(
            &xml.replace("id=\"8\"", "id=\"4\""),
            "ppt/slides/slide1.xml",
            &edits
        )
        .is_err());
        assert!(patch_part(
            &xml.replace("id=\"8\"", "id=\"04\""),
            "ppt/slides/slide1.xml",
            &edits
        )
        .is_err());
        assert!(plan(
            baseline.replace(old, "- Wrong role").as_bytes(),
            &graph,
            range.as_bytes(),
            &hash,
            "pptx"
        )
        .is_err());
    }

    #[test]
    fn rejects_nonstandard_signature_parts_found_through_root_relationships() {
        let file = tempfile::tempfile().unwrap();
        let mut archive = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        archive.start_file("_rels/.rels", options).unwrap();
        archive.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="signed" Type="http://schemas.openxmlformats.org/package/2006/relationships/&#100;igital-signature/origin" Target="customSignature/origin.sigs"/></Relationships>"#).unwrap();
        archive
            .start_file("customSignature/origin.sigs", options)
            .unwrap();
        let file = archive.finish().unwrap();
        assert!(matches!(
            open_unsigned_package(file),
            Err(Error::Unsupported(_))
        ));
    }

    fn node(id: &str, text: &str, offset: usize) -> Value {
        json!({
            "id": id,
            "layer": "body",
            "kind": "paragraph",
            "editability": "editable_in_place",
            "content": {"$kind": "text", "text": text},
            "raw_slice": {
                "part_uri": "/word/document.xml",
                "kind": "xml_element",
                "start_offset": offset,
                "end_offset": offset + 30,
                "sha256": "digest"
            }
        })
    }

    fn mapping(id: &str, text: &str, baseline: &str) -> Value {
        let index = baseline.find(text).unwrap();
        let start = baseline[..index].encode_utf16().count();
        let length = text.encode_utf16().count() + 1;
        json!({
            "role": "primary_text",
            "node_id": id,
            "projection_block_id": id,
            "markdown_range": {"start": start, "end": start + length, "length": length}
        })
    }
}
