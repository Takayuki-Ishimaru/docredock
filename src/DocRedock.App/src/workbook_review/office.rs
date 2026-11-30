use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Seek},
};

use serde_json::json;

use super::{
    cell_address, cell_ref, child, hidden_columns, is_el, parse_xml, part_relationships, part_text,
    read_styles_part, relationship_path, resolve_part, rid, take_budget,
    validate_visible_sheet_selection, workbook_sheet_parts, xlsx_cell_text, xlsx_rich_text,
    xlsx_row_hidden, Archive, BoxError, A_NS, MAX_SHEET_CELLS, MAX_SHEET_COLS, MAX_SHEET_ROWS,
    MAX_TOTAL_TEXT, RID_NS, S_NS,
};
use crate::{
    cancellation,
    layout::{Asset, AssetRequest},
    sheet_drawing::{inference_anchors, render_sheet_drawing, worksheet_print_rect},
    sheet_layout::{
        render_sheet_layout, render_sheet_layout_in_area, PrintArea, SheetArea, SheetDisplay,
    },
    workbook_review::{hash, Cell, Note, Picture, Sheet, Workbook, WorkbookReviewOptions},
};

const BOOK: &str = "xl/workbook.xml";
const MAX_SHEETS: usize = 256;
const MAX_LAYOUT: usize = 60 * 1024 * 1024;
const MAX_DRAWING_OBJECTS: usize = 8192;
const SHEET_DRAWING_NAMESPACES: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing",
    "http://purl.oclc.org/ooxml/drawingml/spreadsheetDrawing",
];
const THREADED_COMMENTS_RELATIONSHIP: &str =
    "http://schemas.microsoft.com/office/2017/10/relationships/threadedComment";
const THREADED_COMMENTS_NAMESPACE: &str =
    "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments";

pub(crate) fn read<R: Read + Seek>(
    zip: zip::ZipArchive<R>,
    selection: &HashSet<String>,
    options: &WorkbookReviewOptions<'_>,
) -> Result<Workbook, BoxError> {
    let mut archive = Archive { zip, total: 0 };
    let workbook_text = part_text(&mut archive, BOOK)?;
    let workbook_xml = parse_xml(&workbook_text, BOOK)?;
    let root = workbook_xml.root_element();
    let book_rels = part_relationships(&mut archive, BOOK)?;
    let sheets = workbook_sheet_parts(&root, &book_rels)?;
    validate_visible_sheet_selection(sheets.iter().map(|(name, _, _)| name.as_str()), selection)?;

    let book_properties = child(&root, S_NS, "workbookPr");
    let date_1904 = flag(book_properties.and_then(|node| node.attribute("date1904")));
    let show_objects = matches!(
        book_properties.and_then(|node| node.attribute("showObjects")),
        None | Some("all")
    );
    let include_hidden = options.content_policy.includes_hidden();
    let styles = read_styles_part(&mut archive, BOOK, &book_rels, "xl/styles.xml")?
        .map(|(part, bytes)| {
            let text = String::from_utf8(bytes)?;
            let masks = super::office_source::check_sheet_styles(&text, &part)?;
            Ok::<_, BoxError>((text, masks))
        })
        .transpose()?;
    let shared_xml = match relationship_path(&book_rels, BOOK, "sharedStrings")? {
        Some(path) => Some(part_text(&mut archive, &path)?),
        None => archive
            .try_part("xl/sharedStrings.xml")?
            .map(String::from_utf8)
            .transpose()?,
    };
    let shared_strings = if let Some(xml) = &shared_xml {
        let doc = parse_xml(xml, "shared strings")?;
        let root = doc.root_element();
        if !is_el(&root, S_NS, "sst") {
            return Err("Invalid shared-string table.".into());
        }
        root.children()
            .filter(|node| is_el(node, S_NS, "si"))
            .map(|node| xlsx_rich_text(&node))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let theme = if show_objects || include_hidden {
        relationship_path(&book_rels, BOOK, "theme")?
            .map(|path| part_text(&mut archive, &path))
            .transpose()?
    } else {
        None
    };

    let mut book = Workbook::default();
    let mut text_budget = MAX_TOTAL_TEXT;
    let mut layout_budget = MAX_LAYOUT;
    for (index, (name, hidden, part)) in sheets.into_iter().enumerate() {
        cancellation::checkpoint()?;
        if !selection.is_empty() && !selection.contains(&crate::sheet_key(&name)) {
            continue;
        }
        book.counts.sheets.0 += 1;
        if hidden && !include_hidden {
            continue;
        }
        if book.sheets.len() == MAX_SHEETS {
            return Err("The workbook review exceeds the worksheet limit.".into());
        }
        book.counts.sheets.1 += 1;
        book.hidden_items_included += usize::from(hidden);
        let print_areas = match worksheet_print_areas(root, index, &name) {
            Ok(areas) => areas,
            Err(()) => {
                book.diagnostics.push(
                    json!({"code": "WorksheetPrintAreaUnsupported", "severity": "warning",
                    "message": "The worksheet print area was not a supported cell range."}),
                );
                Vec::new()
            }
        };
        let sheet_text = part_text(&mut archive, &part)?;
        let sheet_xml = parse_xml(&sheet_text, &part)?;
        let root = sheet_xml.root_element();
        if !is_el(&root, S_NS, "worksheet") {
            return Err("Invalid worksheet root.".into());
        }
        let mut sheet = Sheet {
            order: index + 1,
            name,
            part,
            rows: Vec::new(),
            notes: Vec::new(),
            pictures: Vec::new(),
            drawing_objects: Vec::new(),
            diagram: None,
            layout_fragment: String::new(),
            print_fragments: Vec::new(),
        };
        sheet.rows = read_rows(
            root,
            styles.as_ref().map(|(_, masks)| masks),
            &shared_strings,
            options,
            &mut text_budget,
            &mut book,
        )?;
        let relationships = part_relationships(&mut archive, &sheet.part)?;
        let notes = read_notes(&mut archive, &sheet.part, &relationships, &mut text_budget)?;
        book.counts.comments.0 += notes.len();
        if include_hidden {
            book.counts.comments.1 += notes.len();
            book.hidden_items_included += notes.len();
            sheet.notes = notes;
        }
        let mut drawing = None;
        let mut drawing_frames = Vec::new();
        if let Some(reference) =
            child(&root, S_NS, "drawing").filter(|_| show_objects || include_hidden)
        {
            let id = rid(&reference).ok_or("Missing worksheet drawing relationship ID.")?;
            let link = relationships
                .get(id)
                .filter(|link| link.is_type("drawing") && !link.external)
                .ok_or("Missing worksheet drawing relationship.")?;
            let path = resolve_part(&sheet.part, link)?;
            let drawing_text = part_text(&mut archive, &path)?;
            let drawing_document = parse_xml(&drawing_text, &path)?;
            let drawing_root = drawing_document.root_element();
            drawing_frames = inference_anchors(root, drawing_root, false)?;
            let recognized_frames = inference_anchors(root, drawing_root, true)?;
            sheet.drawing_objects = drawing_objects(
                drawing_root,
                &recognized_frames,
                &drawing_frames,
                &sheet.name,
                &path,
                include_hidden,
                &mut book,
            );
            if options.include_diagrams {
                sheet.diagram = crate::visual_inference::worksheet_drawing(
                    &sheet_text,
                    &drawing_text,
                    options.visual_inference,
                    include_hidden,
                )?;
            }
            if let Some(crate::Block::Diagram(diagram)) = &sheet.diagram {
                if let Some(code) = diagram.diagnostic() {
                    book.diagnostics
                        .push(json!({"code": code, "severity": "warning",
                        "message": "The worksheet drawing requires source review."}));
                }
            }
            let drawing_rels = part_relationships(&mut archive, &path)?;
            sheet.pictures = read_pictures(
                &mut archive,
                &drawing_text,
                &path,
                &drawing_rels,
                options,
                &mut text_budget,
                &mut book,
            )?;
            drawing = Some(render_sheet_drawing(
                &sheet_text,
                &drawing_text,
                theme.as_deref(),
                |request| match request {
                    AssetRequest::Chart(id) => {
                        let Some(link) = drawing_rels
                            .get(id)
                            .filter(|link| !link.external && link.is_type("chart"))
                        else {
                            return Ok(None);
                        };
                        part_text(&mut archive, &resolve_part(&path, link)?)
                            .map(|text| Some(Asset::Chart(text)))
                    }
                    AssetRequest::Picture {
                        relationship,
                        owner: None,
                    } if !options.omit_images => {
                        super::slide_picture(&mut archive, &path, drawing_rels.get(relationship))
                    }
                    AssetRequest::Model3d(id) => {
                        super::model_3d_part(&mut archive, &path, drawing_rels.get(id))
                    }
                    _ => Ok(None),
                },
            )?);
        }
        sheet.layout_fragment = render_sheet_layout(
            &sheet_text,
            styles.as_ref().map(|(xml, _)| xml.as_str()),
            shared_xml.as_deref(),
            &sheet.name,
            SheetDisplay {
                date_1904,
                drawing: drawing.as_ref(),
            },
        )?;
        for warning in drawing.iter().flat_map(|drawing| drawing.warnings.iter()) {
            book.diagnostics.push(json!({"code": "WorksheetDrawingReview", "severity": "warning", "message": warning}));
        }
        take_budget(&mut layout_budget, sheet.layout_fragment.len())?;
        for area in print_areas {
            cancellation::checkpoint()?;
            let rect = worksheet_print_rect(root, area)?;
            let visible = drawing_frames
                .iter()
                .any(|(_, frame)| rect.intersects(*frame));
            let print = render_sheet_layout_in_area(
                &sheet_text,
                styles.as_ref().map(|(xml, _)| xml.as_str()),
                shared_xml.as_deref(),
                &sheet.name,
                SheetDisplay {
                    date_1904,
                    drawing: drawing.as_ref().filter(|_| visible),
                },
                Some(PrintArea {
                    cells: area,
                    drawing_origin: rect.pixel_origin(),
                }),
            );
            match print {
                Ok(print) => {
                    take_budget(&mut layout_budget, print.len())?;
                    sheet.print_fragments.push(print);
                }
                Err(_) => {
                    book.diagnostics.push(json!({"code": "WorksheetPrintAreaUnsupported", "severity": "warning",
                        "message": "The worksheet print layout could not be rendered. The screen layout is available."}));
                    sheet.print_fragments.clear();
                    break;
                }
            }
        }
        book.sheets.push(sheet);
    }
    Ok(book)
}

fn drawing_objects(
    root: roxmltree::Node<'_, '_>,
    recognized: &[(roxmltree::NodeId, [i64; 4])],
    visible: &[(roxmltree::NodeId, [i64; 4])],
    sheet: &str,
    part: &str,
    include_hidden: bool,
    workbook: &mut Workbook,
) -> Vec<serde_json::Value> {
    let visible_frames: std::collections::HashMap<_, _> = visible.iter().copied().collect();
    let mut output = Vec::new();
    for (index, (id, raw_frame)) in recognized.iter().enumerate() {
        let Some(node) = root.document().get_node(*id) else {
            continue;
        };
        let (kind, nonvisual) = match node.tag_name().name() {
            "pic" => ("picture", "nvPicPr"),
            "cxnSp" => ("connector", "nvCxnSpPr"),
            "grpSp" => ("group", "nvGrpSpPr"),
            "graphicFrame" => ("chart", "nvGraphicFramePr"),
            _ => ("shape", "nvSpPr"),
        };
        let frame = visible_frames.get(id);
        if kind != "picture" {
            workbook.counts.drawings.0 += 1;
        }
        if frame.is_none() && !include_hidden {
            continue;
        }
        if kind != "picture" {
            workbook.counts.drawings.1 += 1;
            workbook.hidden_items_included += usize::from(frame.is_none());
        }
        let object_id = child(&node, SHEET_DRAWING_NAMESPACES, nonvisual)
            .and_then(|node| child(&node, SHEET_DRAWING_NAMESPACES, "cNvPr"))
            .and_then(|node| node.attribute("id"))
            .filter(|id| id.parse::<u32>().is_ok())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("drawing-{}", index + 1));
        let [x, y, width, height] = frame.unwrap_or(raw_frame).map(|unit| unit as f64 / 9_525.0);
        let transform = child(&node, SHEET_DRAWING_NAMESPACES, "xfrm").or_else(|| {
            ["spPr", "grpSpPr"].into_iter().find_map(|name| {
                child(&node, SHEET_DRAWING_NAMESPACES, name)
                    .and_then(|node| child(&node, A_NS, "xfrm"))
            })
        });
        let rotation = transform
            .and_then(|node| node.attribute("rot"))
            .and_then(|text| text.parse::<i32>().ok())
            .map_or(0.0, |angle| f64::from(angle) / 60_000.0);
        let (sin, cos) = rotation.to_radians().sin_cos();
        let sx = if transform.is_some_and(|node| flag(node.attribute("flipH"))) {
            -1.0
        } else {
            1.0
        };
        let sy = if transform.is_some_and(|node| flag(node.attribute("flipV"))) {
            -1.0
        } else {
            1.0
        };
        let (a, b, c, d) = (cos * sx, sin * sx, -sin * sy, cos * sy);
        let e = x + (width - a * width - c * height) / 2.0;
        let f = y + (height - b * width - d * height) / 2.0;
        output.push(json!({"objectId": object_id, "kind": kind, "sheetName": sheet, "sourcePart": part,
            "width": width, "height": height, "transform": {"a": a, "b": b, "c": c, "d": d, "e": e, "f": f},
            "sourceLocators": [{"kind": "drawing_part", "value": part}, {"kind": "shape_id", "value": object_id}]}));
    }
    output
}

fn worksheet_print_areas(
    workbook: roxmltree::Node<'_, '_>,
    order: usize,
    name: &str,
) -> Result<Vec<SheetArea>, ()> {
    let mut areas = Vec::new();
    let Some(names) = child(&workbook, S_NS, "definedNames") else {
        return Ok(areas);
    };
    for definition in names.children().filter(|node| {
        is_el(node, S_NS, "definedName")
            && node
                .attribute("name")
                .is_some_and(|name| name.eq_ignore_ascii_case("_xlnm.Print_Area"))
            && node
                .attribute("localSheetId")
                .and_then(|index| index.parse::<usize>().ok())
                == Some(order)
    }) {
        let formula = definition.text().ok_or(())?;
        let formula = formula.trim().strip_prefix('=').unwrap_or(formula.trim());
        let mut start = 0;
        let mut quoted = false;
        for (index, character) in formula.char_indices() {
            if character == '\'' {
                quoted = !quoted;
            }
            if character == ',' && !quoted {
                areas.push(worksheet_print_area(&formula[start..index], name).ok_or(())?);
                if areas.len() >= 32 {
                    return Err(());
                }
                start = index + 1;
            }
        }
        if quoted || areas.len() == 32 {
            return Err(());
        }
        areas.push(worksheet_print_area(&formula[start..], name).ok_or(())?);
    }
    Ok(areas)
}

fn worksheet_print_area(value: &str, sheet_name: &str) -> Option<SheetArea> {
    let value = value.trim();
    let bounds = if let Some((name, reference)) = value.rsplit_once('!') {
        let name = name.trim();
        let name = name
            .strip_prefix('\'')
            .and_then(|name| name.strip_suffix('\''))
            .unwrap_or(name);
        if crate::sheet_key(&name.replace("''", "'")) != crate::sheet_key(sheet_name) {
            return None;
        }
        reference
    } else {
        value
    };
    let bounds = bounds.replace('$', "").to_ascii_uppercase();
    let (first, last) = bounds.split_once(':').unwrap_or((&bounds, &bounds));
    let (first_row, first_column) = cell_ref(first)?;
    let (last_row, last_column) = cell_ref(last)?;
    (first_row <= last_row
        && first_column <= last_column
        && last_row < MAX_SHEET_ROWS
        && last_column < MAX_SHEET_COLS)
        .then_some(SheetArea {
            first_row: first_row as u32,
            last_row: last_row as u32,
            first_column: first_column as u32,
            last_column: last_column as u32,
        })
}

fn read_rows(
    root: roxmltree::Node<'_, '_>,
    masks: Option<&super::SheetMasks>,
    shared: &[String],
    options: &WorkbookReviewOptions<'_>,
    budget: &mut usize,
    book: &mut Workbook,
) -> Result<Vec<Vec<Cell>>, BoxError> {
    if let Some(masks) = masks {
        masks.check_worksheet(root)?;
    }
    let merges = read_merges(root)?;
    let columns = hidden_columns(&root)?;
    let rows = child(&root, S_NS, "sheetData").ok_or("Worksheet has no sheetData.")?;
    let include_hidden = options.content_policy.includes_hidden();
    let mut next_row = 0;
    let mut output = Vec::new();
    for row in rows.children().filter(|node| is_el(node, S_NS, "row")) {
        cancellation::checkpoint()?;
        let index = match row.attribute("r") {
            Some(index) => index
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .ok_or("Invalid worksheet row reference.")?,
            None => next_row,
        };
        if !(next_row..MAX_SHEET_ROWS).contains(&index) {
            return Err("Worksheet rows are out of order or exceed the row limit.".into());
        }
        next_row = index + 1;
        let row_hidden = xlsx_row_hidden(&row);
        let mut next_column = 0;
        let mut output_row = Vec::new();
        for cell in row.children().filter(|node| is_el(node, S_NS, "c")) {
            let column = match cell.attribute("r") {
                Some(reference) => match cell_ref(reference) {
                    Some((r, c)) if r == index => c,
                    _ => return Err("Invalid worksheet cell reference.".into()),
                },
                None => next_column,
            };
            if !(next_column..MAX_SHEET_COLS).contains(&column) {
                return Err("Worksheet cells are out of order or exceed the column limit.".into());
            }
            next_column = column + 1;
            book.counts.cells.0 += 1;
            if book.counts.cells.0 > MAX_SHEET_CELLS {
                return Err("The workbook review exceeds the cell limit.".into());
            }
            let formula_node = child(&cell, S_NS, "f");
            book.counts.formulas.0 += usize::from(formula_node.is_some());
            let dimension_hidden = row_hidden || columns[column];
            if dimension_hidden && !include_hidden {
                continue;
            }
            let replacement = masks
                .map(|mask| mask.replacement(&cell))
                .transpose()?
                .flatten();
            let value = if let Some(replacement) = replacement.filter(|_| !include_hidden) {
                take_budget(budget, replacement.len())?;
                replacement.to_owned()
            } else {
                xlsx_cell_text(&cell, shared, budget)?
            };
            let merge_range = merges.get(&(index, column)).cloned();
            if value.is_empty() && formula_node.is_none() && merge_range.is_none() {
                continue;
            }
            let concealed = include_hidden
                && (dimension_hidden || replacement.is_some_and(|visible| visible != value));
            book.hidden_items_included += usize::from(concealed);
            book.counts.cells.1 += 1;
            book.counts.formulas.1 += usize::from(formula_node.is_some());
            let formula = formula_node
                .filter(|_| options.show_formulas && (include_hidden || replacement.is_none()))
                .and_then(|node| node.text())
                .map(str::to_owned);
            if let Some(formula) = &formula {
                take_budget(budget, formula.len())?;
            }
            let missing_cached_value = formula_node.is_some()
                && child(&cell, S_NS, "v")
                    .and_then(|node| node.text())
                    .is_none_or(str::is_empty);
            output_row.push(Cell {
                row: index + 1,
                column: column + 1,
                address: cell_address(index, column),
                value,
                merge_range,
                formula,
                concealed,
                missing_cached_value,
            });
        }
        if !output_row.is_empty() {
            output.push(output_row);
        }
    }
    Ok(output)
}

fn read_merges(
    root: roxmltree::Node<'_, '_>,
) -> Result<BTreeMap<(usize, usize), String>, BoxError> {
    let mut merges = BTreeMap::new();
    let Some(list) = child(&root, S_NS, "mergeCells") else {
        return Ok(merges);
    };
    for entry in list
        .children()
        .filter(|node| is_el(node, S_NS, "mergeCell"))
    {
        let reference = entry.attribute("ref").ok_or("Missing merge range.")?;
        let (start, end) = reference.split_once(':').unwrap_or((reference, reference));
        let first = cell_ref(start).ok_or("Invalid merge range start.")?;
        let last = cell_ref(end).ok_or("Invalid merge range end.")?;
        if first.0 > last.0
            || first.1 > last.1
            || last.0 >= MAX_SHEET_ROWS
            || last.1 >= MAX_SHEET_COLS
            || merges.insert(first, reference.to_owned()).is_some()
        {
            return Err("Invalid or duplicate merge range.".into());
        }
    }
    Ok(merges)
}

fn read_notes<R: Read + Seek>(
    archive: &mut Archive<R>,
    part: &str,
    relationships: &std::collections::HashMap<String, super::Rel>,
    budget: &mut usize,
) -> Result<Vec<Note>, BoxError> {
    let mut threaded = Vec::new();
    let mut legacy = Vec::new();
    for link in relationships.values().filter(|link| !link.external) {
        if link.kind == THREADED_COMMENTS_RELATIONSHIP {
            threaded.push(resolve_part(part, link)?);
        } else if link.is_type("comments") {
            legacy.push(resolve_part(part, link)?);
        }
    }
    threaded.sort();
    threaded.dedup();
    legacy.sort();
    legacy.dedup();
    let mut notes = BTreeMap::<_, Note>::new();
    for part in threaded {
        let text = part_text(archive, &part)?;
        let xml = parse_xml(&text, &part)?;
        for node in xml
            .root_element()
            .children()
            .filter(|node| node.has_tag_name((THREADED_COMMENTS_NAMESPACE, "threadedComment")))
        {
            let Some(key) = note_position(node.attribute("ref")) else {
                continue;
            };
            let text = node
                .children()
                .find(|node| node.has_tag_name((THREADED_COMMENTS_NAMESPACE, "text")))
                .and_then(|node| node.text())
                .unwrap_or_default()
                .trim();
            if text.is_empty() {
                continue;
            }
            take_budget(budget, text.len() + 1)?;
            let note = notes.entry(key).or_insert_with(|| Note {
                address: cell_address(key.0, key.1),
                author: None,
                text: String::new(),
            });
            if !note.text.is_empty() {
                note.text.push('\n');
            }
            note.text.push_str(text);
        }
    }
    for part in legacy {
        let text = part_text(archive, &part)?;
        let xml = parse_xml(&text, &part)?;
        let root = xml.root_element();
        if !is_el(&root, S_NS, "comments") {
            return Err("Invalid worksheet comment part.".into());
        }
        let authors = child(&root, S_NS, "authors")
            .into_iter()
            .flat_map(|list| list.children())
            .filter(|node| is_el(node, S_NS, "author"))
            .map(|node| node.text().unwrap_or_default())
            .collect::<Vec<_>>();
        for node in child(&root, S_NS, "commentList")
            .into_iter()
            .flat_map(|list| list.children())
            .filter(|node| is_el(node, S_NS, "comment"))
        {
            let Some(key) = note_position(node.attribute("ref")) else {
                continue;
            };
            if notes.contains_key(&key) {
                continue;
            }
            let Some(body) = child(&node, S_NS, "text") else {
                continue;
            };
            let comment = xlsx_rich_text(&body)?;
            let author = node
                .attribute("authorId")
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| authors.get(index).copied())
                .filter(|text| !text.trim().is_empty());
            let text = author
                .and_then(|author| comment.trim().strip_prefix(author)?.strip_prefix(':'))
                .unwrap_or(&comment)
                .trim();
            if text.is_empty() {
                continue;
            }
            take_budget(budget, text.len() + author.map_or(0, str::len))?;
            notes.insert(
                key,
                Note {
                    address: cell_address(key.0, key.1),
                    author: author.map(str::to_owned),
                    text: text.to_owned(),
                },
            );
        }
    }
    Ok(notes.into_values().collect())
}

fn note_position(address: Option<&str>) -> Option<(usize, usize)> {
    let (row, column) = cell_ref(&address?.to_ascii_uppercase())?;
    (row < MAX_SHEET_ROWS && column < MAX_SHEET_COLS).then_some((row, column))
}

fn read_pictures<R: Read + Seek>(
    archive: &mut Archive<R>,
    xml: &str,
    part: &str,
    relationships: &std::collections::HashMap<String, super::Rel>,
    options: &WorkbookReviewOptions<'_>,
    budget: &mut usize,
    book: &mut Workbook,
) -> Result<Vec<Picture>, BoxError> {
    let drawing = parse_xml(xml, part)?;
    let mut pictures = Vec::new();
    for anchor in drawing.root_element().children().filter(|node| {
        ["twoCellAnchor", "oneCellAnchor", "absoluteAnchor"]
            .iter()
            .any(|name| is_el(node, SHEET_DRAWING_NAMESPACES, name))
    }) {
        let range = drawing_range(anchor);
        for picture in anchor
            .descendants()
            .filter(|node| is_el(node, SHEET_DRAWING_NAMESPACES, "pic"))
        {
            cancellation::checkpoint()?;
            book.counts.images.0 += 1;
            if book.counts.images.0 > MAX_DRAWING_OBJECTS {
                return Err("The workbook review exceeds the drawing object limit.".into());
            }
            let properties = child(&picture, SHEET_DRAWING_NAMESPACES, "nvPicPr")
                .and_then(|node| child(&node, SHEET_DRAWING_NAMESPACES, "cNvPr"));
            let hidden = flag(properties.and_then(|node| node.attribute("hidden")))
                || picture
                    .ancestors()
                    .take_while(|node| *node != anchor)
                    .any(|node| {
                        child(&node, SHEET_DRAWING_NAMESPACES, "nvGrpSpPr")
                            .and_then(|node| child(&node, SHEET_DRAWING_NAMESPACES, "cNvPr"))
                            .is_some_and(|node| flag(node.attribute("hidden")))
                    });
            if hidden && !options.content_policy.includes_hidden() {
                continue;
            }
            book.hidden_items_included += usize::from(hidden);
            book.counts.images.1 += 1;
            let description = properties
                .and_then(|node| {
                    node.attribute("descr")
                        .filter(|value| !value.is_empty())
                        .or_else(|| node.attribute("name"))
                })
                .unwrap_or("Worksheet image")
                .to_owned();
            take_budget(budget, description.len())?;
            let object_id = properties
                .and_then(|node| node.attribute("id"))
                .filter(|id| id.bytes().all(|byte| byte.is_ascii_digit()))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("image-{}", pictures.len() + 1));
            let relationship = child(&picture, SHEET_DRAWING_NAMESPACES, "blipFill")
                .and_then(|fill| child(&fill, A_NS, "blip"))
                .and_then(|blip| RID_NS.iter().find_map(|ns| blip.attribute((*ns, "embed"))))
                .map(str::to_owned);
            let asset_name = if options.omit_images {
                None
            } else {
                picture_asset(
                    archive,
                    part,
                    relationship.as_ref().and_then(|id| relationships.get(id)),
                    book,
                )?
            };
            if asset_name.is_none() {
                let (code, severity, message) = if options.omit_images {
                    (
                        "ImageOmitted",
                        "information",
                        "The image was replaced by its description.",
                    )
                } else {
                    (
                        "ImageNotWritten",
                        "warning",
                        "The image could not be written. Its description was kept.",
                    )
                };
                book.diagnostics
                    .push(json!({"code": code, "severity": severity, "message": message}));
            }
            pictures.push(Picture {
                object_id,
                description,
                drawing_part: part.to_owned(),
                relationship,
                range: range.clone(),
                asset_name,
            });
        }
    }
    Ok(pictures)
}

fn picture_asset<R: Read + Seek>(
    archive: &mut Archive<R>,
    part: &str,
    link: Option<&super::Rel>,
    book: &mut Workbook,
) -> Result<Option<String>, BoxError> {
    let Some(Asset::Picture(bytes)) = super::slide_picture(archive, part, link)? else {
        return Ok(None);
    };
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?;
    let extension = match reader.format() {
        Some(image::ImageFormat::Png) => "png",
        Some(image::ImageFormat::Jpeg) => "jpg",
        Some(image::ImageFormat::Gif) => "gif",
        Some(image::ImageFormat::Bmp) => "bmp",
        Some(image::ImageFormat::WebP) => "webp",
        _ => return Ok(None),
    };
    if !reader.into_dimensions().is_ok_and(|(width, height)| {
        (1..=16_384).contains(&width)
            && (1..=16_384).contains(&height)
            && u64::from(width) * u64::from(height) <= 16_777_216
    }) {
        return Ok(None);
    }
    let name = format!("{}.{extension}", hash(&bytes));
    book.assets.entry(name.clone()).or_insert(bytes);
    Ok(Some(name))
}

fn drawing_range(anchor: roxmltree::Node<'_, '_>) -> Option<String> {
    fn position(anchor: roxmltree::Node<'_, '_>, name: &str) -> Option<(usize, usize)> {
        let point = child(&anchor, SHEET_DRAWING_NAMESPACES, name)?;
        let row = child(&point, SHEET_DRAWING_NAMESPACES, "row")?
            .text()?
            .parse::<usize>()
            .ok()?;
        let column = child(&point, SHEET_DRAWING_NAMESPACES, "col")?
            .text()?
            .parse::<usize>()
            .ok()?;
        (row < MAX_SHEET_ROWS && column < MAX_SHEET_COLS).then_some((row, column))
    }
    let (first_row, first_column) = position(anchor, "from")?;
    let start = cell_address(first_row, first_column);
    match position(anchor, "to") {
        Some((row, column))
            if row >= first_row
                && column >= first_column
                && (row, column) != (first_row, first_column) =>
        {
            Some(format!("{start}:{}", cell_address(row, column)))
        }
        _ => Some(start),
    }
}

fn flag(text: Option<&str>) -> bool {
    matches!(text.map(str::trim), Some("1" | "true"))
}
