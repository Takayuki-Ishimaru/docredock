use super::{
    child, is_el, model_3d_part, parse_xml, part_relationships, part_text, read_styles_part,
    relationship_path, resolve_part, rid, slide_picture, validate_visible_sheet_selection,
    workbook_sheet_parts, Archive, BoxError, Format, Rel, SheetMasks, S_NS,
};
use crate::{
    layout::{Asset, AssetRequest},
    sheet_drawing::{render_sheet_drawing, SheetDrawing},
    sheet_layout::{render_sheet_layout, SheetDisplay},
    word_layout,
};
use std::{
    collections::HashMap,
    io::{Read, Seek},
};

const MAX_SOURCE_HTML: usize = 60 * 1024 * 1024;
const MAX_SHEETS: usize = 256;
const WORD_DOCUMENT: &str = "word/document.xml";
const WORKBOOK: &str = "xl/workbook.xml";

pub(crate) fn render<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
    format: Format,
    output: &mut String,
    selection: &std::collections::HashSet<String>,
) -> Result<(), BoxError> {
    let mut archive = Archive { zip, total: 0 };
    match format {
        Format::Docx => {
            let document = part_text(&mut archive, WORD_DOCUMENT)?;
            let relationships = part_relationships(&mut archive, WORD_DOCUMENT)?;
            let fragment = render_word(&mut archive, &document, &relationships)?;
            append(output, &fragment)
        }
        Format::Xlsx => {
            let relationships = part_relationships(&mut archive, WORKBOOK)?;
            let workbook_xml = part_text(&mut archive, WORKBOOK)?;
            let workbook = parse_xml(&workbook_xml, WORKBOOK)?;
            let root = workbook.root_element();
            let sheets = workbook_sheet_parts(&root, &relationships)?;
            validate_visible_sheet_selection(
                sheets
                    .iter()
                    .filter_map(|(name, hidden, _)| (!hidden).then_some(name.as_str())),
                selection,
            )?;
            let properties = child(&root, S_NS, "workbookPr");
            let date_1904 = properties
                .and_then(|properties| properties.attribute("date1904"))
                .is_some_and(|value| matches!(value, "1" | "true"));
            let show_drawings = matches!(
                properties.and_then(|properties| properties.attribute("showObjects")),
                None | Some("all")
            );
            let styles = read_styles_part(&mut archive, WORKBOOK, &relationships, "xl/styles.xml")?
                .map(|(path, bytes)| {
                    let text = utf8_part(&path, bytes)?;
                    check_sheet_styles(&text, &path)?;
                    Ok::<_, BoxError>(text)
                })
                .transpose()?;
            let shared = match relationship_path(&relationships, WORKBOOK, "sharedStrings")? {
                Some(path) => Some(part_text(&mut archive, &path)?),
                None => archive
                    .try_part("xl/sharedStrings.xml")?
                    .map(|bytes| utf8_part("xl/sharedStrings.xml", bytes))
                    .transpose()?,
            };
            let theme_path = if show_drawings {
                relationship_path(&relationships, WORKBOOK, "theme")?
            } else {
                None
            };
            let mut theme = None;
            let mut visible = 0;
            for (name, hidden, path) in sheets {
                if hidden || !selection.is_empty() && !selection.contains(&crate::sheet_key(&name))
                {
                    continue;
                }
                visible += 1;
                if visible > MAX_SHEETS {
                    return Err("The workbook exceeds the visible worksheet limit.".into());
                }
                let sheet = part_text(&mut archive, &path)?;
                let drawing = if show_drawings {
                    sheet_drawing(
                        &mut archive,
                        &path,
                        &sheet,
                        theme_path.as_deref(),
                        &mut theme,
                    )?
                } else {
                    None
                };
                let fragment = render_sheet_layout(
                    &sheet,
                    styles.as_deref(),
                    shared.as_deref(),
                    &name,
                    SheetDisplay {
                        date_1904,
                        drawing: drawing.as_ref(),
                    },
                )?;
                append(output, &fragment)?;
            }
            if visible == 0 {
                return Err("The workbook has no visible worksheets.".into());
            }
            Ok(())
        }
        _ => Err("This source-layout reader requires DOCX or XLSX.".into()),
    }
}

fn sheet_drawing<R: Read + Seek>(
    archive: &mut Archive<R>,
    sheet_path: &str,
    sheet: &str,
    theme_path: Option<&str>,
    theme: &mut Option<String>,
) -> Result<Option<SheetDrawing>, BoxError> {
    let xml = parse_xml(sheet, sheet_path)?;
    let root = xml.root_element();
    let mut drawings = root.children().filter(|node| is_el(node, S_NS, "drawing"));
    let Some(drawing) = drawings.next() else {
        return Ok(None);
    };
    if drawings.next().is_some() {
        return Err("A worksheet has multiple drawing references.".into());
    }
    let id = rid(&drawing).ok_or("Missing worksheet drawing relationship ID.")?;
    let rels = part_relationships(archive, sheet_path)?;
    let link = rels
        .get(id)
        .filter(|rel| rel.is_type("drawing"))
        .ok_or("Missing worksheet drawing relationship.")?;
    let path = resolve_part(sheet_path, link)?;
    let drawing_xml = part_text(archive, &path)?;
    let rels = part_relationships(archive, &path)?;
    if theme.is_none() {
        if let Some(theme_path) = theme_path {
            *theme = Some(part_text(archive, theme_path)?);
        }
    }
    let rendered =
        render_sheet_drawing(
            sheet,
            &drawing_xml,
            theme.as_deref(),
            |request| match request {
                AssetRequest::Chart(id) => {
                    let Some(link) = rels
                        .get(id)
                        .filter(|rel| !rel.external && rel.is_type("chart"))
                    else {
                        return Ok(None);
                    };
                    let chart_path = resolve_part(&path, link)?;
                    part_text(archive, &chart_path).map(|xml| Some(Asset::Chart(xml)))
                }
                AssetRequest::Picture {
                    relationship,
                    owner: None,
                } => slide_picture(archive, &path, rels.get(relationship)),
                AssetRequest::Model3d(id) => model_3d_part(archive, &path, rels.get(id)),
                _ => Ok(None),
            },
        )?;
    Ok(Some(rendered))
}

pub(super) fn render_word<R: Read + Seek>(
    archive: &mut Archive<R>,
    document: &str,
    relationships: &HashMap<String, Rel>,
) -> Result<String, BoxError> {
    let styles = read_styles_part(archive, WORD_DOCUMENT, relationships, "word/styles.xml")?
        .map(|(path, bytes)| utf8_part(&path, bytes))
        .transpose()?;
    let settings = match relationship_path(relationships, WORD_DOCUMENT, "settings")? {
        Some(path) => Some(part_text(archive, &path)?),
        None => archive
            .try_part("word/settings.xml")?
            .map(|bytes| utf8_part("word/settings.xml", bytes))
            .transpose()?,
    };
    let theme = relationship_path(relationships, WORD_DOCUMENT, "theme")?
        .map(|path| part_text(archive, &path))
        .transpose()?;
    word_layout::render_word_layout_with_assets(
        document,
        styles.as_deref(),
        settings.as_deref(),
        theme.as_deref(),
        &mut |request| match request {
            AssetRequest::Chart(id) => {
                let Some(link) = relationships
                    .get(id)
                    .filter(|rel| !rel.external && rel.is_type("chart"))
                else {
                    return Ok(None);
                };
                let path = resolve_part(WORD_DOCUMENT, link)?;
                part_text(archive, &path).map(|xml| Some(Asset::Chart(xml)))
            }
            AssetRequest::Picture {
                relationship,
                owner: None,
            } => slide_picture(archive, WORD_DOCUMENT, relationships.get(relationship)),
            AssetRequest::Model3d(id) => {
                model_3d_part(archive, WORD_DOCUMENT, relationships.get(id))
            }
            _ => Ok(None),
        },
    )
}

fn append(output: &mut String, fragment: &str) -> Result<(), BoxError> {
    if fragment.len() > MAX_SOURCE_HTML.saturating_sub(output.len()) {
        return Err("Office source HTML exceeds 60 MiB.".into());
    }
    output.push_str(fragment);
    Ok(())
}

fn utf8_part(path: &str, bytes: Vec<u8>) -> Result<String, BoxError> {
    String::from_utf8(bytes).map_err(|error| format!("'{path}' is not valid UTF-8: {error}").into())
}

pub(super) fn check_sheet_styles(text: &str, path: &str) -> Result<SheetMasks, BoxError> {
    let doc = parse_xml(text, path)?;
    if !is_el(&doc.root_element(), S_NS, "styleSheet") {
        return Err(format!("'{path}' has no styleSheet element").into());
    }
    SheetMasks::read(doc.root_element())
}
