//! Applies generated content to an existing package while keeping its
//! presentation, workbook, or document section settings and relationships.

use super::{
    add, escape, media, media_name, owned_relationships, pptx, word, xlsx, ImageIds,
    OFFICE_RELATIONSHIP, PNG, RELATIONSHIPS,
};
use crate::{
    markdown_render::{
        assets::Raster,
        blocks::{pictures, Block},
        invalid, Format,
    },
    Error,
};
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs::{self, File},
    io::{Cursor, Read},
    path::Path,
};
use zip::{ZipArchive, ZipWriter};

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const PRESENTATION: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const CONTENT_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const SLIDE_TYPE: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
const MAX_TEMPLATE_XML: u64 = 4 * 1024 * 1024;
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
const MAX_EXPANSION: u64 = 1024 * 1024 * 1024;

pub(super) fn write(
    output: &mut File,
    path: &Path,
    format: Format,
    blocks: &[Block],
    title: Option<&str>,
) -> Result<(), Error> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension()))
        || !fs::symlink_metadata(path)?.file_type().is_file()
    {
        return Err(Error::InvalidInput(
            "The template must be an unlinked file with the selected Office extension.",
        ));
    }
    let data = crate::read_input(path, crate::MAX_FILE_BYTES)?;
    let (mut archive, package_format) = crate::open_office(&data)?;
    let expected = match format {
        Format::Docx => crate::Format::Docx,
        Format::Pptx => crate::Format::Pptx,
        Format::Xlsx => crate::Format::Xlsx,
        _ => {
            return Err(Error::InvalidInput(
                "Only Office render formats accept templates.",
            ))
        }
    };
    if package_format != expected {
        return Err(Error::InvalidInput(
            "The template contents do not match the selected Office format.",
        ));
    }
    validate_archive(&mut archive)?;
    let root = match format {
        Format::Docx => "word/document.xml",
        Format::Pptx => "ppt/presentation.xml",
        Format::Xlsx => "xl/workbook.xml",
        _ => unreachable!(),
    };
    let rels = read_xml(&mut archive, "_rels/.rels")?;
    let declared = target(&rels, "", None, "officeDocument")?;
    if declared != root {
        return Err(Error::Unsupported(
            "The template uses a nonstandard primary part.",
        ));
    }
    let mut changes = PackageChanges::new(&mut archive)?;
    match format {
        Format::Docx => {
            let mut ids = ImageIds::new();
            for (id, raster) in media(blocks) {
                let part = changes.image(raster, "word");
                let rel = changes.relationship(&mut archive, root, "image", &part, id)?;
                ids.insert(id, rel);
            }
            let picture_count = blocks.iter().flat_map(pictures).count();
            let first_id = first_word_picture_id(&mut archive, picture_count)?;
            let generated = word::document(blocks, &ids, first_id)?;
            changes.merge(&mut archive, root, &generated, format)?;
        }
        Format::Xlsx => {
            let workbook = read_xml(&mut archive, root)?;
            let rels = read_xml(&mut archive, "xl/_rels/workbook.xml.rels")?;
            let workbook = xml(&workbook)?;
            let sheets = child(workbook.root_element(), SHEET, "sheets")?;
            let sheet = sheets
                .children()
                .find(|node| {
                    node.has_tag_name((SHEET, "sheet"))
                        && matches!(node.attribute("state"), None | Some("visible"))
                })
                .ok_or(Error::Unsupported(
                    "The XLSX template has no visible worksheet.",
                ))?;
            let id = sheet
                .attribute((OFFICE_RELATIONSHIP, "id"))
                .ok_or_else(invalid_part)?;
            let name = target(&rels, root, Some(id), "worksheet")?;
            let (worksheet, rows) = xlsx::worksheet(blocks)?;
            let generated = format!("{worksheet}</worksheet>");
            changes.merge(&mut archive, &name, &generated, format)?;
            worksheet_pictures(&mut archive, &name, blocks, rows, &mut changes)?;
        }
        Format::Pptx => {
            presentation(&mut archive, root, blocks, title, &mut changes)?;
        }
        _ => unreachable!(),
    }
    changes.write(&mut archive, output)
}

fn first_word_picture_id(archive: &mut Archive<'_>, picture_count: usize) -> Result<u32, Error> {
    if picture_count == 0 {
        return Ok(1);
    }
    let mut largest = 0u32;
    for index in 0..archive.len() {
        crate::cancellation::checkpoint()?;
        let entry = archive.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?.into_owned();
        if !name.starts_with("word/") || !name.ends_with(".xml") || name == "word/document.xml" {
            continue;
        }
        drop(entry);
        let content = read_xml(archive, &name)?;
        let document = xml(&content)?;
        for drawing in document
            .descendants()
            .filter(|node| node.has_tag_name((word::WORD_DRAWING, "docPr")))
        {
            let id = drawing
                .attribute("id")
                .and_then(|id| id.parse().ok())
                .ok_or_else(invalid_part)?;
            largest = largest.max(id);
        }
    }
    largest
        .checked_add(picture_count as u32 + 1)
        .ok_or_else(invalid_part)?;
    Ok(largest + 1)
}

fn worksheet_pictures<'a>(
    archive: &mut Archive<'_>,
    part: &str,
    blocks: &'a [Block],
    rows: usize,
    changes: &mut PackageChanges<'a>,
) -> Result<(), Error> {
    let media = media(blocks);
    if media.is_empty() {
        return Ok(());
    }
    let mut sheet = changes.xml.remove(part).ok_or_else(invalid_part)?;
    let document = xml(&sheet)?;
    let root = document.root_element();
    let mut existing = root
        .children()
        .filter(|node| node.has_tag_name((SHEET, "drawing")));
    let (drawing, original) = match existing.next() {
        Some(link) => {
            if existing.next().is_some() {
                return Err(invalid_part());
            }
            let id = link
                .attribute((OFFICE_RELATIONSHIP, "id"))
                .ok_or_else(invalid_part)?;
            let rels = read_xml(archive, &relationship_part(part))?;
            let name = target(&rels, part, Some(id), "drawing")?;
            let source = read_xml(archive, &name)?;
            (name, Some(source))
        }
        None => (
            changes.allocate("xl/drawings/docredock-drawing", "xml", xlsx::DRAWING_TYPE),
            None,
        ),
    };
    let mut ids = ImageIds::new();
    for (id, raster) in media {
        let image = changes.image(raster, "xl");
        let relationship = changes.relationship(archive, &drawing, "image", &image, id)?;
        ids.insert(id, relationship);
    }
    let generated = if let Some(source) = original {
        let document = xml(&source)?;
        let drawing = document.root_element();
        let (first_row, first_id) = drawing_extent(drawing, rows)?;
        let anchors = xlsx::drawing_anchors(blocks, first_row, first_id, &ids)?;
        append_xml(&source, drawing, &anchors)?
    } else {
        let relationship = changes.relationship(archive, part, "drawing", &drawing, 1)?;
        let reference = xlsx::drawing_reference(&relationship);
        let after_drawing = [
            "legacyDrawing",
            "legacyDrawingHF",
            "picture",
            "oleObjects",
            "controls",
            "webPublishItems",
            "tableParts",
            "extLst",
        ];
        if let Some(following) = root.children().find(|node| {
            node.is_element()
                && node.tag_name().namespace() == Some(SHEET)
                && after_drawing.contains(&node.tag_name().name())
        }) {
            sheet.insert_str(following.range().start, &reference);
            xml(&sheet)?;
        } else {
            sheet = append_xml(&sheet, root, &reference)?;
        }
        xlsx::drawing_part(&xlsx::drawing_anchors(blocks, rows, 1, &ids)?)
    };
    changes.xml.insert(drawing, generated);
    changes.xml.insert(part.to_owned(), sheet);
    Ok(())
}

fn drawing_extent(root: Node<'_, '_>, mut rows: usize) -> Result<(usize, u32), Error> {
    let drawing = xlsx::DRAWING;
    if !root.has_tag_name((drawing, "wsDr")) {
        return Err(invalid_part());
    }
    let mut highest_id = 0u32;
    for node in root
        .descendants()
        .filter(|node| node.has_tag_name((drawing, "cNvPr")))
    {
        let id = node
            .attribute("id")
            .and_then(|id| id.parse().ok())
            .ok_or_else(invalid_part)?;
        highest_id = highest_id.max(id);
    }
    for anchor in root.children().filter(Node::is_element) {
        let number = |node: Node<'_, '_>, attribute: &str| {
            node.attribute(attribute)
                .and_then(|value| value.parse::<usize>().ok())
                .ok_or_else(invalid_part)
        };
        let row = |marker| -> Result<usize, Error> {
            child(child(anchor, drawing, marker)?, drawing, "row")?
                .text()
                .and_then(|value| value.trim().parse().ok())
                .ok_or_else(invalid_part)
        };
        let bottom = match anchor.tag_name().name() {
            "twoCellAnchor" => row("to")?,
            "oneCellAnchor" => row("from")?
                .saturating_add(number(child(anchor, drawing, "ext")?, "cy")?.div_ceil(190_500)),
            "absoluteAnchor" => {
                let pos = child(anchor, drawing, "pos")?;
                let y = pos
                    .attribute("y")
                    .and_then(|value| value.parse::<i64>().ok())
                    .ok_or_else(invalid_part)?
                    .max(0) as usize;
                y.saturating_add(number(child(anchor, drawing, "ext")?, "cy")?)
                    .div_ceil(190_500)
            }
            _ => continue,
        };
        rows = rows.max(bottom);
    }
    Ok((rows, highest_id.checked_add(1).ok_or_else(invalid_part)?))
}

struct PackageChanges<'a> {
    content_types: String,
    overrides: String,
    reserved: HashSet<String>,
    xml: BTreeMap<String, String>,
    rels: BTreeMap<String, RelationshipChanges>,
    rasters: BTreeMap<String, &'a Raster>,
    images: HashMap<usize, String>,
}

struct RelationshipChanges {
    source: String,
    ids: HashSet<String>,
    new_entries: String,
}

impl<'a> PackageChanges<'a> {
    fn new(archive: &mut Archive<'_>) -> Result<Self, Error> {
        let content_types = read_xml(archive, "[Content_Types].xml")?;
        let parsed = xml(&content_types)?;
        let root = parsed.root_element();
        if !root.has_tag_name((CONTENT_TYPES, "Types")) {
            return Err(invalid_part());
        }
        let mut reserved = HashSet::new();
        for index in 0..archive.len() {
            let entry = archive.by_index(index).map_err(invalid)?;
            reserved.insert(
                entry
                    .name()
                    .map_err(invalid)?
                    .trim_end_matches('/')
                    .to_ascii_lowercase(),
            );
        }
        for entry in root
            .children()
            .filter(|node| node.has_tag_name((CONTENT_TYPES, "Override")))
        {
            let part = entry
                .attribute("PartName")
                .and_then(|name| name.strip_prefix('/'))
                .ok_or_else(invalid_part)?;
            reserved.insert(part.to_ascii_lowercase());
        }
        Ok(Self {
            content_types,
            overrides: String::new(),
            reserved,
            xml: BTreeMap::new(),
            rels: BTreeMap::new(),
            rasters: BTreeMap::new(),
            images: HashMap::new(),
        })
    }

    fn allocate(&mut self, prefix: &str, extension: &str, content_type: &str) -> String {
        for index in 0.. {
            let suffix = if index == 0 {
                String::new()
            } else {
                format!("-{index}")
            };
            let part = format!("{prefix}{suffix}.{extension}");
            if self
                .reserved
                .contains(&relationship_part(&part).to_ascii_lowercase())
            {
                continue;
            }
            if self.reserved.insert(part.to_ascii_lowercase()) {
                self.add_override(&part, content_type);
                return part;
            }
        }
        unreachable!()
    }

    fn add_override(&mut self, part: &str, content_type: &str) {
        let _ = write!(
            self.overrides,
            r#"<Override xmlns="{CONTENT_TYPES}" PartName="/{part}" ContentType="{content_type}"/>"#
        );
    }

    fn allocate_slide(&mut self, next: &mut usize) -> String {
        loop {
            let part = format!("ppt/slides/slide{next}.xml");
            *next += 1;
            if self
                .reserved
                .contains(&relationship_part(&part).to_ascii_lowercase())
            {
                continue;
            }
            if self.reserved.insert(part.to_ascii_lowercase()) {
                self.add_override(&part, SLIDE_TYPE);
                return part;
            }
        }
    }

    fn image(&mut self, raster: &'a Raster, folder: &str) -> String {
        if let Some(name) = self.images.get(&raster.id) {
            return name.clone();
        }
        let name = media_name(raster.id);
        let stem = name.strip_suffix(".png").expect("generated image suffix");
        let part = self.allocate(&format!("{folder}/media/{stem}"), "png", PNG);
        self.images.insert(raster.id, part.clone());
        self.rasters.insert(part.clone(), raster);
        part
    }

    fn relationship(
        &mut self,
        archive: &mut Archive<'_>,
        source: &str,
        kind: &str,
        target: &str,
        number: usize,
    ) -> Result<String, Error> {
        let name = relationship_part(source);
        let rels = match self.rels.entry(name) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let source = if self.reserved.contains(&entry.key().to_ascii_lowercase()) {
                    read_xml(archive, entry.key())?
                } else {
                    owned_relationships(&[])
                };
                let document = xml(&source)?;
                let root = document.root_element();
                if !root.has_tag_name((RELATIONSHIPS, "Relationships")) {
                    return Err(invalid_part());
                }
                let mut ids = HashSet::new();
                for node in root.children().filter(Node::is_element) {
                    let id = node.attribute("Id").ok_or_else(invalid_part)?;
                    if !ids.insert(id.to_owned()) {
                        return Err(invalid_part());
                    }
                }
                entry.insert(RelationshipChanges {
                    source,
                    ids,
                    new_entries: String::new(),
                })
            }
        };
        let id = (0..)
            .map(|suffix| format!("rIdDocRedock{number}_{suffix}"))
            .find(|id| rels.ids.insert(id.clone()))
            .expect("relationship IDs are bounded by the XML limit");
        let _ = write!(
            rels.new_entries,
            r#"<Relationship xmlns="{RELATIONSHIPS}" Id="{id}" Type="{OFFICE_RELATIONSHIP}/{kind}" Target="/{}"/>"#,
            escape(target)
        );
        Ok(id)
    }

    fn merge(
        &mut self,
        archive: &mut Archive<'_>,
        name: &str,
        generated: &str,
        format: Format,
    ) -> Result<(), Error> {
        let original = read_xml(archive, name)?;
        let merged = merge(&original, generated, format)?;
        xml(&merged)?;
        self.xml.insert(name.to_owned(), merged);
        Ok(())
    }

    fn write(mut self, archive: &mut Archive<'_>, output: &mut File) -> Result<(), Error> {
        for (name, rels) in self.rels {
            let current = xml(&rels.source)?;
            let updated = append_xml(&rels.source, current.root_element(), &rels.new_entries)?;
            self.xml.insert(name, updated);
        }
        if !self.overrides.is_empty() {
            let current = xml(&self.content_types)?;
            let updated = append_xml(&self.content_types, current.root_element(), &self.overrides)?;
            self.xml.insert("[Content_Types].xml".to_owned(), updated);
        }
        let mut replacement = ZipWriter::new(output);
        for index in 0..archive.len() {
            crate::cancellation::checkpoint()?;
            let entry = archive.by_index(index).map_err(invalid)?;
            let name = entry.name().map_err(invalid)?;
            if let Some(content) = self.xml.remove(name.as_ref()) {
                add(&mut replacement, name.as_ref(), content)?;
            } else {
                replacement.raw_copy_file(entry).map_err(invalid)?;
            }
        }
        for (name, content) in self.xml {
            add(&mut replacement, &name, content)?;
        }
        for (name, raster) in self.rasters {
            add(&mut replacement, &name, &raster.png)?;
        }
        replacement.finish().map_err(invalid)?;
        Ok(())
    }
}

fn relationship_part(source: &str) -> String {
    match source.rsplit_once('/') {
        Some((folder, name)) => format!("{folder}/_rels/{name}.rels"),
        None => format!("_rels/{source}.rels"),
    }
}

fn append_xml(content: &str, parent: Node<'_, '_>, children: &str) -> Result<String, Error> {
    let range = parent.range();
    let current = &content[range.clone()];
    let mut result = content.to_owned();
    if let Some(start) = current.rfind("</").filter(|_| !current.ends_with("/>")) {
        result.insert_str(range.start + start, children);
    } else if current.ends_with("/>") {
        let name = current[1..]
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .next()
            .ok_or_else(invalid_part)?;
        result.replace_range(range.end - 2..range.end, &format!(">{children}</{name}>"));
    } else {
        return Err(invalid_part());
    }
    xml(&result)?;
    Ok(result)
}

fn presentation<'a>(
    archive: &mut Archive<'_>,
    root: &str,
    blocks: &'a [Block],
    title: Option<&str>,
    changes: &mut PackageChanges<'a>,
) -> Result<(), Error> {
    let source = read_xml(archive, root)?;
    let rels = read_xml(archive, &relationship_part(root))?;
    let document = xml(&source)?;
    let layout = document.root_element();
    let slide_list = child(layout, PRESENTATION, "sldIdLst")?;
    let (visible, existing_ids) = visible_slides(archive, slide_list, &rels, root)?;
    let dimensions = layout
        .children()
        .find(|node| node.has_tag_name((PRESENTATION, "sldSz")))
        .map(|size| {
            let measure = |key| {
                size.attribute(key)
                    .and_then(|value| value.parse::<u32>().ok())
                    .filter(|value| (1_000_000..=100_000_000).contains(value))
                    .ok_or_else(invalid_part)
            };
            Ok::<_, Error>((measure("cx")?, measure("cy")?))
        })
        .transpose()?
        .unwrap_or((12_192_000, 6_858_000));
    let generated = pptx::prepare(blocks, title, dimensions)?;
    let media = media(blocks);
    let mut new_ids = String::new();
    let mut next_slide = 1;
    let mut ids = (256..2_147_483_648).filter(|id| !existing_ids.contains(id));
    let mut base_layout = None;
    for (index, slide) in generated.iter().enumerate() {
        crate::cancellation::checkpoint()?;
        let new_part;
        let part = match visible.get(index) {
            Some(part) => part,
            None => {
                if base_layout.is_none() {
                    let base_slide = visible.last().ok_or_else(invalid_part)?;
                    let base_rels = read_xml(archive, &relationship_part(base_slide))?;
                    let part = target(&base_rels, base_slide, None, "slideLayout")?;
                    let layout = read_xml(archive, &part)?;
                    if !xml(&layout)?
                        .root_element()
                        .has_tag_name((PRESENTATION, "sldLayout"))
                    {
                        return Err(invalid_part());
                    }
                    base_layout = Some(part);
                }
                let id = ids.next().ok_or_else(invalid_part)?;
                new_part = changes.allocate_slide(&mut next_slide);
                let relationship =
                    changes.relationship(archive, root, "slide", &new_part, index + 1)?;
                let _ = write!(
                    new_ids,
                    r#"<p:sldId xmlns:p="{PRESENTATION}" xmlns:r="{OFFICE_RELATIONSHIP}" id="{id}" r:id="{relationship}"/>"#,
                );
                changes.relationship(
                    archive,
                    &new_part,
                    "slideLayout",
                    base_layout.as_deref().ok_or_else(invalid_part)?,
                    1,
                )?;
                &new_part
            }
        };
        let embed = if let Some(picture) = slide.picture() {
            let id = picture.raster.id;
            let image = changes.image(media[&id], "ppt");
            Some(changes.relationship(archive, part, "image", &image, id)?)
        } else {
            None
        };
        let generated = slide.xml(dimensions, embed.as_deref());
        if index < visible.len() {
            changes.merge(archive, part, &generated, Format::Pptx)?;
        } else {
            xml(&generated)?;
            changes.xml.insert(part.to_owned(), generated);
        }
    }
    if !new_ids.is_empty() {
        changes
            .xml
            .insert(root.to_owned(), append_xml(&source, slide_list, &new_ids)?);
    }
    Ok(())
}

fn invalid_part() -> Error {
    Error::InvalidInput("A required template XML part or relationship is missing or ambiguous.")
}

fn xml(content: &str) -> Result<Document<'_>, Error> {
    Document::parse_with_options(
        content,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 750_000,
            ..ParsingOptions::default()
        },
    )
    .map_err(invalid)
}

fn read_xml(archive: &mut Archive<'_>, name: &str) -> Result<String, Error> {
    let entry = archive.by_name(name).map_err(invalid)?;
    if entry.size() > MAX_TEMPLATE_XML {
        return Err(Error::Unsupported("A template XML part exceeds 4 MiB."));
    }
    let size = entry.size();
    let mut content = String::new();
    entry
        .take(MAX_TEMPLATE_XML + 1)
        .read_to_string(&mut content)?;
    if content.len() as u64 != size {
        return Err(invalid_part());
    }
    Ok(content)
}

fn validate_archive(archive: &mut Archive<'_>) -> Result<(), Error> {
    crate::restore::validate_unsigned_office(archive)?;
    let mut expanded = 0u64;
    let mut names = HashSet::new();
    for index in 0..archive.len() {
        crate::cancellation::checkpoint()?;
        let entry = archive.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?.into_owned();
        let normalized = name.trim_end_matches('/').to_ascii_lowercase();
        if !safe_part(&name)
            || !names.insert(normalized.clone())
            || normalized.contains("vbaproject")
            || normalized.starts_with("_xmlsignatures/")
        {
            return Err(Error::InvalidInput(
                "The template contains an unsafe, duplicate, macro, or signature part.",
            ));
        }
        let size = entry.size();
        expanded = expanded.checked_add(size).ok_or_else(invalid_part)?;
        if size > MAX_ENTRY
            || expanded > MAX_EXPANSION
            || size > entry.compressed_size().saturating_mul(100)
        {
            return Err(Error::Unsupported(
                "The template exceeds its package expansion limits.",
            ));
        }
        if normalized.ends_with(".xml") || normalized.ends_with(".rels") {
            drop(entry);
            let content = read_xml(archive, &name)?;
            let parsed = xml(&content)?;
            if normalized.ends_with(".rels") {
                if !parsed
                    .root_element()
                    .has_tag_name((RELATIONSHIPS, "Relationships"))
                    || parsed
                        .root_element()
                        .children()
                        .filter(Node::is_element)
                        .any(|node| {
                            !node.has_tag_name((RELATIONSHIPS, "Relationship"))
                                || node
                                    .attribute("TargetMode")
                                    .is_some_and(|mode| !mode.eq_ignore_ascii_case("internal"))
                                || node
                                    .attribute("Target")
                                    .is_none_or(|target| !safe_relationship(target))
                        })
                {
                    return Err(Error::Unsupported(
                        "External or malformed template relationships are not supported.",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn safe_part(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with("//")
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && name
            .trim_end_matches('/')
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

fn safe_relationship(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("//")
        && !name.contains(['\\', ':', '?', '#', '%'])
        && !name.chars().any(char::is_control)
}

fn target(rels: &str, source: &str, id: Option<&str>, kind: &str) -> Result<String, Error> {
    let rels = xml(rels)?;
    let mut matches = rels.root_element().children().filter(|node| {
        node.has_tag_name((RELATIONSHIPS, "Relationship"))
            && id.is_none_or(|id| node.attribute("Id") == Some(id))
            && node
                .attribute("Type")
                .and_then(|value| value.strip_prefix(OFFICE_RELATIONSHIP))
                .and_then(|suffix| suffix.strip_prefix('/'))
                == Some(kind)
    });
    let name = matches
        .next()
        .and_then(|node| node.attribute("Target"))
        .ok_or_else(invalid_part)?;
    if matches.next().is_some() || !safe_relationship(name) {
        return Err(invalid_part());
    }
    resolve_target(source, name)
}

fn visible_slides(
    archive: &mut Archive<'_>,
    slides: Node<'_, '_>,
    rels: &str,
    source: &str,
) -> Result<(Vec<String>, HashSet<u32>), Error> {
    let rels = xml(rels)?;
    let mut targets = HashMap::new();
    for rel in rels.root_element().children().filter(|node| {
        node.has_tag_name((RELATIONSHIPS, "Relationship"))
            && node
                .attribute("Type")
                .and_then(|value| value.strip_prefix(OFFICE_RELATIONSHIP))
                == Some("/slide")
    }) {
        let id = rel.attribute("Id").ok_or_else(invalid_part)?;
        let target = rel.attribute("Target").ok_or_else(invalid_part)?;
        if targets.insert(id, target).is_some() {
            return Err(invalid_part());
        }
    }
    let mut used = HashSet::new();
    let mut ids = HashSet::new();
    let mut visible = Vec::new();
    for slide in slides
        .children()
        .filter(|node| node.has_tag_name((PRESENTATION, "sldId")))
    {
        crate::cancellation::checkpoint()?;
        let id = slide
            .attribute((OFFICE_RELATIONSHIP, "id"))
            .ok_or_else(invalid_part)?;
        let numeric = slide
            .attribute("id")
            .and_then(|id| id.parse::<u32>().ok())
            .filter(|id| (256..2_147_483_648).contains(id))
            .ok_or_else(invalid_part)?;
        if !ids.insert(numeric) {
            return Err(invalid_part());
        }
        let name = resolve_target(source, targets.get(id).ok_or_else(invalid_part)?)?;
        if !used.insert(name.clone()) {
            return Err(invalid_part());
        }
        let content = read_xml(archive, &name)?;
        let document = xml(&content)?;
        let root = document.root_element();
        if !root.has_tag_name((PRESENTATION, "sld")) {
            return Err(invalid_part());
        }
        match root.attribute("show") {
            Some("0" | "false") => {}
            None | Some("1" | "true") => visible.push(name),
            _ => return Err(invalid_part()),
        }
    }
    if visible.is_empty() {
        return Err(Error::Unsupported(
            "The PowerPoint template has no visible slide.",
        ));
    }
    Ok((visible, ids))
}

fn resolve_target(source: &str, name: &str) -> Result<String, Error> {
    if !safe_relationship(name) {
        return Err(invalid_part());
    }
    let mut path = Vec::new();
    if !name.starts_with('/') {
        path.extend(
            source
                .rsplit_once('/')
                .map(|(base, _)| base.split('/'))
                .into_iter()
                .flatten(),
        );
    }
    for piece in name.trim_start_matches('/').split('/') {
        match piece {
            "" | "." => return Err(invalid_part()),
            ".." if path.pop().is_some() => {}
            ".." => return Err(invalid_part()),
            value => path.push(value),
        }
    }
    let output = path.join("/");
    if !safe_part(&output) {
        return Err(invalid_part());
    }
    Ok(output)
}

fn child<'a, 'i>(node: Node<'a, 'i>, ns: &str, name: &str) -> Result<Node<'a, 'i>, Error> {
    let mut children = node.children().filter(|node| node.has_tag_name((ns, name)));
    let child = children.next().ok_or_else(invalid_part)?;
    if children.next().is_some() {
        return Err(invalid_part());
    }
    Ok(child)
}

fn merge(original: &str, generated: &str, format: Format) -> Result<String, Error> {
    let old = xml(original)?;
    let new = xml(generated)?;
    let (current, incoming) = (section(&old, format)?, section(&new, format)?);
    let (tag, prefixes) = match format {
        Format::Docx => ("w:body", [(Some("w"), WORD)].as_slice()),
        Format::Xlsx => ("sheetData", [(None, SHEET)].as_slice()),
        Format::Pptx => (
            "p:spTree",
            [
                (Some("p"), PRESENTATION),
                (Some("a"), DRAWING),
                (Some("r"), OFFICE_RELATIONSHIP),
            ]
            .as_slice(),
        ),
        _ => unreachable!(),
    };
    let mut replacement = format!("<{tag}");
    let mut seen = HashSet::new();
    for &(prefix, uri) in prefixes {
        namespace(&mut replacement, prefix, uri);
        seen.insert(prefix);
    }
    for field in current.namespaces() {
        if seen.insert(field.name()) {
            namespace(&mut replacement, field.name(), field.uri());
        } else if prefixes
            .iter()
            .any(|(prefix, uri)| *prefix == field.name() && *uri != field.uri())
        {
            return Err(Error::Unsupported(
                "The template has a conflicting Office namespace prefix.",
            ));
        }
    }
    replacement.push('>');
    for element in incoming.children().filter(Node::is_element) {
        if format != Format::Docx || !element.has_tag_name((WORD, "sectPr")) {
            replacement.push_str(&generated[element.range()]);
        }
    }
    if format == Format::Docx {
        if let Some(section) = current
            .children()
            .find(|node| node.has_tag_name((WORD, "sectPr")))
        {
            replacement.push_str(&original[section.range()]);
        }
    }
    let _ = write!(replacement, "</{tag}>");
    let mut result = original.to_owned();
    result.replace_range(current.range(), &replacement);
    if format == Format::Xlsx {
        let (max_col, max_row) = spreadsheet_extent(incoming)?;
        let original_root = old.root_element();
        for element in original_root.children().filter(Node::is_element) {
            if element.has_tag_name((SHEET, "mergeCells")) {
                for merge in element
                    .children()
                    .filter(|node| node.has_tag_name((SHEET, "mergeCell")))
                {
                    let reference = merge.attribute("ref").ok_or_else(invalid_part)?;
                    let (first, last) = reference.split_once(':').ok_or_else(invalid_part)?;
                    let (min_col, min_row) = sheet_coordinate(first)?;
                    let (last_col, last_row) = sheet_coordinate(last)?;
                    if last_col < min_col || last_row < min_row {
                        return Err(invalid_part());
                    }
                    if min_col <= max_col && min_row <= max_row {
                        return Err(Error::Unsupported(
                            "Template merged cells overlap the new worksheet content.",
                        ));
                    }
                }
            }
            if element.has_tag_name((SHEET, "tableParts"))
                && element.children().any(|node| node.is_element())
            {
                return Err(Error::Unsupported(
                    "The first visible template worksheet contains a structured table.",
                ));
            }
        }
        // The dimension precedes sheetData. Updating after its replacement
        // keeps the original dimension attribute range valid.
        let mut dimensions = original_root
            .children()
            .filter(|node| node.has_tag_name((SHEET, "dimension")));
        if let Some(dimension) = dimensions.next() {
            if dimensions.next().is_some() || dimension.range().end > current.range().start {
                return Err(invalid_part());
            }
            let reference = dimension.attribute_node("ref").ok_or_else(invalid_part)?;
            let range = if max_col <= 1 && max_row <= 1 {
                "A1".to_owned()
            } else {
                format!("A1:{}{}", xlsx::column_name(max_col), max_row)
            };
            result.replace_range(reference.range_value(), &range);
        }
    } else if format == Format::Pptx
        && old
            .root_element()
            .children()
            .any(|node| node.has_tag_name((PRESENTATION, "timing")))
    {
        return Err(Error::Unsupported(
            "The selected PowerPoint template slide contains animations.",
        ));
    }
    Ok(result)
}

fn spreadsheet_extent(sheet_data: Node<'_, '_>) -> Result<(usize, usize), Error> {
    let mut maximum = (0, 0);
    for cell in sheet_data
        .descendants()
        .filter(|node| node.has_tag_name((SHEET, "c")))
    {
        let (column, row) = sheet_coordinate(cell.attribute("r").ok_or_else(invalid_part)?)?;
        maximum = (maximum.0.max(column), maximum.1.max(row));
    }
    Ok(maximum)
}

fn sheet_coordinate(reference: &str) -> Result<(usize, usize), Error> {
    let reference = reference.trim_start_matches('$');
    let columns = reference.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&columns) {
        return Err(invalid_part());
    }
    let column = reference[..columns].bytes().fold(0usize, |total, letter| {
        total * 26 + usize::from(letter - b'A' + 1)
    });
    let row = reference[columns..]
        .trim_start_matches('$')
        .parse::<usize>()
        .map_err(invalid)?;
    if !(1..=16_384).contains(&column) || !(1..=1_048_576).contains(&row) {
        return Err(invalid_part());
    }
    Ok((column, row))
}

fn section<'a, 'i>(document: &'a Document<'i>, format: Format) -> Result<Node<'a, 'i>, Error> {
    let root = document.root_element();
    match format {
        Format::Docx => child(root, WORD, "body"),
        Format::Xlsx => child(root, SHEET, "sheetData"),
        Format::Pptx => child(child(root, PRESENTATION, "cSld")?, PRESENTATION, "spTree"),
        _ => unreachable!(),
    }
}

fn namespace(output: &mut String, prefix: Option<&str>, uri: &str) {
    if let Some(prefix) = prefix {
        let _ = write!(output, r#" xmlns:{prefix}="{}""#, escape(uri));
    } else {
        let _ = write!(output, r#" xmlns="{}""#, escape(uri));
    }
}
