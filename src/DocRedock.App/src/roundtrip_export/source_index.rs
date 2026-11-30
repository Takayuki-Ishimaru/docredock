use std::{
    collections::HashMap,
    io::{Read, Seek},
    sync::Arc,
};

use serde_json::{json, Value};

use crate::{restore, Error};

use super::invalid;

const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WORD_DOCUMENT: &str = "word/document.xml";
const MAX_INDEX_INPUT: usize = 8 * 1024 * 1024;
const MAX_RELATIONS: usize = 100_000;
const MAX_WORD_XML: usize = 16 * 1024 * 1024;

pub(super) struct WordSource {
    pub xml: String,
    pub structural: bool,
}

pub(super) struct SlideSource {
    pub part: String,
    pub number: usize,
    pub xml: String,
}

pub(super) struct SheetSource {
    pub part: String,
    pub name: String,
    pub xml: String,
    pub formulas: bool,
    pub structure: Option<Arc<restore::worksheet::structure::VerifiedBook>>,
    pub shared_strings: Option<Arc<restore::worksheet::shared::Table>>,
}

pub(super) struct Index {
    pub entries: Value,
    pub relationships: Value,
    pub word: Option<WordSource>,
    pub slides: Vec<SlideSource>,
    pub sheets: Vec<SheetSource>,
    pub macro_enabled: bool,
    pub encrypted: bool,
    pub signed: bool,
}

pub(super) fn make<R: Read + Seek + Clone>(
    mut archive: zip::ZipArchive<R>,
    extension: &str,
    warnings: &mut Vec<String>,
) -> Result<Index, Error> {
    let mut entries = Vec::with_capacity(archive.len());
    let mut relationship_names = Vec::new();
    let mut names_budget = MAX_INDEX_INPUT;
    let mut macro_enabled = matches!(extension, "docm" | "xlsm" | "pptm");
    let mut encrypted = false;
    let mut signed = false;
    for position in 0..archive.len() {
        let entry = archive.by_index_raw(position).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?;
        names_budget = names_budget
            .checked_sub(name.len() + 100)
            .ok_or(Error::Unsupported(
                "The Office source inventory exceeds its size limit.",
            ))?;
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("_xmlsignatures/") {
            signed = true;
        }
        if lower.rsplit('/').next() == Some("vbaproject.bin") {
            macro_enabled = true;
        }
        encrypted |= entry.encrypted();
        if entry.is_file() && lower.ends_with(".rels") {
            relationship_names.push(name.to_string());
        }
        entries.push(json!({
            "name": name, "size": entry.size(), "compressed_size": entry.compressed_size(),
            "crc32": entry.crc32(),
        }));
    }
    let mut remaining = MAX_INDEX_INPUT;
    let mut relationships = Vec::new();
    let mut unindexed = 0usize;
    for name in relationship_names {
        let Some(xml) = read_xml(&mut archive, &name, remaining) else {
            unindexed += 1;
            continue;
        };
        remaining -= xml.len();
        let Ok(doc) = roxmltree::Document::parse_with_options(&xml, options()) else {
            unindexed += 1;
            continue;
        };
        let root = doc.root_element();
        if !root.has_tag_name((REL_NS, "Relationships")) {
            unindexed += 1;
            continue;
        }
        let count = root
            .children()
            .filter(|node| node.has_tag_name((REL_NS, "Relationship")))
            .count();
        if count > MAX_RELATIONS.saturating_sub(relationships.len()) {
            unindexed += 1;
            continue;
        }
        let mut rows = Vec::new();
        let mut properties = 0usize;
        for node in root
            .children()
            .filter(|node| node.has_tag_name((REL_NS, "Relationship")))
        {
            let Some(id) = node.attribute("Id") else {
                continue;
            };
            let Some(kind) = node.attribute("Type") else {
                continue;
            };
            let Some(target) = node.attribute("Target") else {
                continue;
            };
            properties = properties.saturating_add(
                id.len()
                    .saturating_add(kind.len())
                    .saturating_add(target.len())
                    .saturating_add(name.len())
                    .saturating_add(100),
            );
            if properties > remaining {
                break;
            }
            let mode = node.attribute("TargetMode").unwrap_or("Internal");
            let lower = kind.to_ascii_lowercase();
            signed |= lower.contains("digital-signature");
            macro_enabled |= lower.rsplit('/').next() == Some("vbaproject");
            rows.push(json!({
                "relationship_part": name, "id": id, "type": kind,
                "target": target, "target_mode": mode,
            }));
        }
        if properties > remaining {
            unindexed += 1;
        } else {
            remaining -= properties;
            relationships.extend(rows);
        }
    }
    if unindexed > 0 {
        warnings.push(format!("{unindexed} relationship parts could not be indexed. The original package retains them."));
    }
    let editable = !macro_enabled
        && !encrypted
        && !signed
        && matches!(extension, "docx" | "pptx" | "xlsx")
        && restore::validate_unsigned_office(&mut archive).is_ok();
    let word = if extension == "docx" && editable && restore::supports_word_text(&mut archive) {
        read_xml(&mut archive, WORD_DOCUMENT, MAX_WORD_XML).map(|xml| WordSource {
            xml,
            structural: restore::supports_word_structure(&mut archive),
        })
    } else {
        None
    };
    let mut slides = Vec::new();
    if extension == "pptx" && editable {
        let mut remaining = MAX_WORD_XML;
        if let Ok(parts) = crate::office::source_slides(archive.clone()) {
            let mut occurrences = HashMap::new();
            for part in &parts {
                *occurrences.entry(part.as_str()).or_insert(0usize) += 1;
            }
            for (number, part) in parts.iter().enumerate() {
                if occurrences.get(part.as_str()) != Some(&1) {
                    continue;
                }
                let Some(xml) = read_xml(&mut archive, part, remaining) else {
                    continue;
                };
                remaining -= xml.len();
                slides.push(SlideSource {
                    part: part.clone(),
                    number: number + 1,
                    xml,
                });
            }
        }
    }
    let mut sheets = Vec::new();
    let editable_sheet = if extension == "xlsx" && editable {
        let has_blank_styles = crate::office::xlsx_has_blank_styles(archive.clone())
            .map_err(Error::InvalidDocument)?;
        if has_blank_styles {
            warnings.push(
                "Excel workbooks with blank number format sections or fixed text display have a read-only projection."
                    .into(),
            );
        }
        !has_blank_styles
    } else {
        false
    };
    if editable_sheet {
        let formulas = restore::xlsx_has_workbook_root(&mut archive);
        let shared_strings = formulas
            .then(|| {
                restore::worksheet::shared::load(&mut archive)
                    .ok()
                    .flatten()
            })
            .flatten()
            .map(Arc::new);
        let mut remaining = MAX_WORD_XML;
        if let Ok(parts) = crate::office::source_sheet_names(archive.clone()) {
            let structure = if formulas {
                match restore::worksheet::structure::verify_book(&mut archive, &parts) {
                    Ok(book) => Some(Arc::new(book)),
                    Err(error) if crate::cancellation::was_cancelled(&error) => return Err(error),
                    Err(_) => None,
                }
            } else {
                None
            };
            let parts = parts.as_array().map_or(&[][..], Vec::as_slice);
            let mut occurrences = HashMap::new();
            for part in parts.iter().filter_map(|sheet| sheet["part"].as_str()) {
                *occurrences.entry(part).or_insert(0usize) += 1;
            }
            for sheet in parts {
                let (Some(name), Some(part)) = (sheet["name"].as_str(), sheet["part"].as_str())
                else {
                    continue;
                };
                if sheet["hidden"] != false || occurrences.get(part) != Some(&1) {
                    continue;
                }
                let Some(xml) = read_xml(&mut archive, part, remaining) else {
                    continue;
                };
                remaining -= xml.len();
                sheets.push(SheetSource {
                    part: part.to_owned(),
                    name: name.to_owned(),
                    xml,
                    formulas,
                    structure: structure.clone(),
                    shared_strings: shared_strings.clone(),
                });
            }
        }
    }
    Ok(Index {
        entries: json!({"schema_version": "1.0", "entries": entries}),
        relationships: json!(relationships),
        word,
        slides,
        sheets,
        macro_enabled,
        encrypted,
        signed,
    })
}

fn read_xml<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    budget: usize,
) -> Option<String> {
    let entry = archive.by_name(name).ok()?;
    if !entry.is_file() || entry.is_symlink() || entry.encrypted() || entry.size() > budget as u64 {
        return None;
    }
    let size = entry.size();
    let mut bytes = Vec::new();
    entry.take(size + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != size {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub(super) fn options<'a>() -> roxmltree::ParsingOptions<'a> {
    roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 1_000_000,
        entity_resolver: None,
    }
}
