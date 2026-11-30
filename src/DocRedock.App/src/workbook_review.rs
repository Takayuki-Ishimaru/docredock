//! Portable review files and native workbook layout in one directory.

mod markdown;
mod publish;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::visual_inference::VisualInferenceMode;
use crate::{
    cancellation, office::workbook_review_source, open_office, read_input, ContentPolicy, Error,
    Format, MAX_FILE_BYTES,
};

#[derive(Clone, Copy)]
pub struct WorkbookReviewOptions<'a> {
    pub sheets: &'a [String],
    pub content_policy: ContentPolicy,
    pub overwrite: bool,
    pub show_formulas: bool,
    pub omit_images: bool,
    pub visual_inference: VisualInferenceMode,
    pub include_diagrams: bool,
}

impl Default for WorkbookReviewOptions<'_> {
    fn default() -> Self {
        Self {
            sheets: &[],
            content_policy: ContentPolicy::Visible,
            overwrite: false,
            show_formulas: false,
            omit_images: false,
            visual_inference: VisualInferenceMode::default(),
            include_diagrams: true,
        }
    }
}

#[derive(Debug)]
pub struct WorkbookReviewExport {
    pub output_path: PathBuf,
    pub bytes_written: u64,
    pub diagnostics: Vec<Value>,
    pub conversion: Value,
    pub review_required: bool,
}

pub(crate) struct Cell {
    pub row: usize,
    pub column: usize,
    pub address: String,
    pub value: String,
    pub merge_range: Option<String>,
    pub formula: Option<String>,
    pub concealed: bool,
    pub missing_cached_value: bool,
}

pub(crate) struct Note {
    pub address: String,
    pub author: Option<String>,
    pub text: String,
}

pub(crate) struct Picture {
    pub object_id: String,
    pub description: String,
    pub drawing_part: String,
    pub relationship: Option<String>,
    pub range: Option<String>,
    pub asset_name: Option<String>,
}

pub(crate) struct Sheet {
    pub order: usize,
    pub name: String,
    pub part: String,
    pub rows: Vec<Vec<Cell>>,
    pub notes: Vec<Note>,
    pub pictures: Vec<Picture>,
    pub drawing_objects: Vec<Value>,
    pub diagram: Option<crate::Block>,
    pub layout_fragment: String,
    pub print_fragments: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub sheets: (usize, usize),
    pub cells: (usize, usize),
    pub comments: (usize, usize),
    pub formulas: (usize, usize),
    pub images: (usize, usize),
    pub drawings: (usize, usize),
}

#[derive(Default)]
pub(crate) struct Workbook {
    pub sheets: Vec<Sheet>,
    pub assets: BTreeMap<String, Vec<u8>>,
    pub counts: Counts,
    pub hidden_items_included: usize,
    pub diagnostics: Vec<Value>,
}

/// Exports a snapshot of an XLSX workbook with public worksheet and source metadata.
pub fn export_workbook_review(
    source: &Path,
    target: &Path,
    options: &WorkbookReviewOptions<'_>,
) -> Result<WorkbookReviewExport, Error> {
    cancellation::checkpoint()?;
    let selected = crate::checked_sheet_selection(options.sheets)?;
    let source_bytes = read_input(source, MAX_FILE_BYTES)?;
    let (archive, format) = open_office(&source_bytes)?;
    if format != Format::Xlsx {
        return Err(Error::InvalidInput(
            "Workbook review export requires XLSX input.",
        ));
    }
    let destination = publish::Destination::new(source, target, options.overwrite)?;
    let source_hash = hash(&source_bytes);
    let source_name = source.file_name().unwrap_or_default().to_string_lossy();
    let mut workbook = workbook_review_source::read(archive, &selected, options)
        .map_err(Error::InvalidDocument)?;
    drop(source_bytes);
    let mut stage = destination.stage()?;
    let file_names = workbook
        .sheets
        .iter()
        .enumerate()
        .map(|(index, sheet)| markdown::sheet_file_name(index + 1, &sheet.name))
        .collect::<Vec<_>>();
    let mut history = workbook
        .sheets
        .iter()
        .enumerate()
        .filter_map(|(index, sheet)| {
            let rank = markdown::history_rank(&sheet.name)?;
            (!sheet.rows.is_empty()
                || !sheet.notes.is_empty()
                || !sheet.pictures.is_empty()
                || sheet.diagram.is_some())
            .then_some((rank, index))
        })
        .collect::<Vec<_>>();
    history.sort_unstable();
    let has_history = !history.is_empty();

    for (index, sheet) in workbook.sheets.iter().enumerate() {
        let is_history = history.iter().any(|(_, number)| *number == index);
        let mut output = markdown::sheet_header(&source_name, &sheet.name, has_history, is_history);
        if !is_history {
            append_sheet(&mut output, sheet, "../assets/")?;
        }
        stage.write(
            Path::new("sheets").join(&file_names[index]),
            output.as_bytes(),
        )?;
    }
    if has_history {
        let names = history
            .iter()
            .map(|(_, index)| workbook.sheets[*index].name.as_str())
            .collect::<Vec<_>>();
        let mut output = markdown::history_header(&source_name, &names);
        for (_, index) in history {
            let sheet = &workbook.sheets[index];
            crate::render::write_heading(&mut output, &sheet.name);
            append_sheet(&mut output, sheet, "assets/")?;
        }
        stage.write("CHANGELOG.md", output.as_bytes())?;
    }
    for (name, data) in &workbook.assets {
        stage.write(Path::new("assets").join(name), data)?;
    }
    let links = workbook
        .sheets
        .iter()
        .zip(&file_names)
        .map(|(sheet, file)| (sheet.name.as_str(), file.as_str()))
        .collect::<Vec<_>>();
    let readme = markdown::readme(
        &source_name,
        options.content_policy.as_str(),
        &links,
        has_history,
        workbook.assets.len(),
    )?;
    stage.write("README.md", readme.as_bytes())?;
    let layout = layout_html(&source_name, &workbook.sheets)?;
    stage.write("layout.html", layout.as_bytes())?;

    let (manifest_sheets, nodes, objects, missing_formulas, unwritten_images) =
        source_metadata(&workbook.sheets, &file_names, options.omit_images);
    stage.write_json(
        "manifest.json",
        &json!({
            "schemaVersion": "1.0", "kind": "docredock-workbook-review",
            "sourceFile": source_name, "sourceSha256": source_hash,
        "convertedAtUtc": utc_export_time(), "portableMarkdown": true, "sheets": manifest_sheets,
        }),
    )?;
    stage.write_json(
        "source-index.json",
        &json!({
            "schemaVersion": "1.0", "sourceFile": source_name,
            "nodes": nodes, "sourceDrawingObjects": objects,
        }),
    )?;
    if workbook.hidden_items_included != 0 {
        workbook.diagnostics.push(json!({
            "code": "HiddenContentIncluded", "severity": "warning",
            "message": "Hidden worksheet content was included. Review the contents before sharing.",
        }));
    }
    if !missing_formulas.is_empty() {
        workbook.diagnostics.push(json!({
            "code": "FormulaWithoutCachedValue", "severity": "warning",
            "message": "Some formula cells have no stored result. This export does not calculate formulas.",
        }));
    }
    let conversion = report(
        &source_name,
        options.content_policy,
        &workbook,
        missing_formulas,
        unwritten_images,
    );
    stage.write_json("conversion-report.json", &conversion)?;
    cancellation::checkpoint()?;
    if hash(&read_input(source, MAX_FILE_BYTES)?) != source_hash {
        return Err(std::io::Error::other(
            "The source file changed during export; the review directory was discarded.",
        )
        .into());
    }
    let bytes_written = stage.publish(destination)?;
    let review_required = workbook
        .diagnostics
        .iter()
        .any(|entry| entry["severity"] == "warning" || entry["severity"] == "error");
    Ok(WorkbookReviewExport {
        output_path: target.to_owned(),
        bytes_written,
        diagnostics: workbook.diagnostics,
        conversion,
        review_required,
    })
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    crate::restore::hex_digest(&Sha256::digest(bytes))
}

fn utc_export_time() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut days = elapsed.as_secs() / 86_400;
    let seconds = elapsed.as_secs() % 86_400;
    let mut year = 1970;
    let leap_year = |year: u64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    loop {
        let length = 365 + u64::from(leap_year(year));
        if days < length {
            break;
        }
        days -= length;
        year += 1;
    }
    let months = [
        31,
        28 + u64::from(leap_year(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month = months
        .iter()
        .position(|length| {
            if days < *length {
                true
            } else {
                days -= *length;
                false
            }
        })
        .unwrap_or(11)
        + 1;
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        days + 1,
        seconds / 3600,
        (seconds / 60) % 60,
        seconds % 60
    )
}

fn append_sheet(output: &mut String, sheet: &Sheet, asset_prefix: &str) -> Result<(), Error> {
    markdown::records(output, &sheet.rows)?;
    if let Some(diagram) = &sheet.diagram {
        crate::render::write_block(output, diagram)?;
        crate::render::check_size(output)?;
    }
    for note in &sheet.notes {
        markdown::append_note(output, &note.address, note.author.as_deref(), &note.text);
        crate::render::check_size(output)?;
    }
    for image in &sheet.pictures {
        markdown::append_image(
            output,
            &image.description,
            image.asset_name.as_deref(),
            asset_prefix,
        );
        crate::render::check_size(output)?;
    }
    Ok(())
}

fn layout_html(source: &str, sheets: &[Sheet]) -> Result<String, Error> {
    let mut output = String::from(concat!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">",
        "<meta name=\"generator\" content=\"DocRedock review\"><title>",
    ));
    html_text(&mut output, source);
    output.push_str(concat!(
        "</title><style>body{font:16px system-ui,sans-serif;margin:2rem;color:#202124}",
        "section{margin:1rem 0}td,th{white-space:pre-wrap}details{padding:1rem 0}dt{font-weight:bold}dd{white-space:pre-wrap}",
        ".source-print-pages{display:none}@media print{.source-screen-layout.has-print-area{display:none}",
        ".source-print-pages{display:block}.worksheet-print-area+.worksheet-print-area{break-before:page}}",
        "</style></head><body><main>\n",
    ));
    for sheet in sheets {
        cancellation::checkpoint()?;
        if sheet.print_fragments.is_empty() {
            output.push_str("<div class=\"source-screen-layout\">");
        } else {
            output.push_str("<div class=\"source-screen-layout has-print-area\">");
        }
        output.push_str(&sheet.layout_fragment);
        if sheet.rows.iter().flatten().any(|cell| cell.concealed) || !sheet.notes.is_empty() {
            output.push_str(
                "<details class=\"worksheet-additional-content\"><summary>Additional content — ",
            );
            html_text(&mut output, &sheet.name);
            output.push_str("</summary><dl>");
            for cell in sheet.rows.iter().flatten().filter(|cell| cell.concealed) {
                entry(&mut output, &cell.address, None, &cell.value);
            }
            for note in &sheet.notes {
                entry(
                    &mut output,
                    &note.address,
                    note.author.as_deref(),
                    &note.text,
                );
            }
            output.push_str("</dl></details>\n");
        }
        output.push_str("</div>\n");
        if !sheet.print_fragments.is_empty() {
            output.push_str("<div class=\"source-print-pages\">\n");
            for fragment in &sheet.print_fragments {
                output.push_str("<div class=\"worksheet-print-area\">");
                output.push_str(fragment);
                output.push_str("</div>\n");
            }
            output.push_str("</div>\n");
        }
        if output.len() > 64 * (1 << 20) {
            return Err(Error::Unsupported(
                "The workbook review layout exceeds 64 MiB.",
            ));
        }
    }
    output.push_str("</main></body></html>\n");
    Ok(output)
}

fn entry(output: &mut String, label: &str, author: Option<&str>, value: &str) {
    output.push_str("<dt>");
    html_text(output, label);
    if let Some(author) = author {
        output.push_str(" — ");
        html_text(output, author);
    }
    output.push_str("</dt><dd>");
    html_text(output, value);
    output.push_str("</dd>");
}

fn html_text(output: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '\0' => output.push('\u{fffd}'),
            _ => output.push(character),
        }
    }
}

type Metadata = (Vec<Value>, Vec<Value>, Vec<Value>, Vec<String>, Vec<String>);

fn source_metadata(sheets: &[Sheet], file_names: &[String], omit_images: bool) -> Metadata {
    let (mut manifest, mut nodes, mut drawings, mut formulas, mut images) = Metadata::default();
    for (sheet, file) in sheets.iter().zip(file_names) {
        let partition = format!("sheet-{}", sheet.name);
        let mut ranges = Vec::new();
        for cell in sheet.rows.iter().flatten() {
            let range = cell.merge_range.as_deref().unwrap_or(&cell.address);
            let node_id = format!("s{}-c{}", sheet.order, cell.address);
            nodes.push(
                json!({"nodeId": node_id, "sheetName": sheet.name, "kind": "Cell",
                "cellRange": range, "sourcePart": sheet.part,
                "sourceLocators": [{"kind": "cell_address", "value": cell.address}]}),
            );
            ranges.push(range);
            if cell.missing_cached_value {
                formulas.push(node_id);
            }
        }
        for note in &sheet.notes {
            nodes.push(json!({"nodeId": format!("s{}-note-{}", sheet.order, note.address),
                "sheetName": sheet.name, "kind": "Comment", "cellRange": note.address,
                "sourcePart": sheet.part, "sourceLocators": [{"kind": "cell_note", "value": note.address}]}));
            if !ranges.contains(&note.address.as_str()) {
                ranges.push(&note.address);
            }
        }
        for (image_index, image) in sheet.pictures.iter().enumerate() {
            let id = format!("s{}-image{}", sheet.order, image_index + 1);
            let mut anchors = vec![
                json!({"kind": "drawing_part", "value": image.drawing_part}),
                json!({"kind": "shape_id", "value": image.object_id}),
            ];
            if let Some(relationship) = &image.relationship {
                anchors.push(json!({"kind": "image_relationship", "value": relationship}));
            }
            let mut node = json!({"nodeId": id, "sheetName": sheet.name, "kind": "Image",
                "sourcePart": image.drawing_part, "sourceLocators": anchors});
            if let Some(range) = &image.range {
                node["cellRange"] = json!(range);
            }
            nodes.push(node);
            let mut drawing = sheet
                .drawing_objects
                .iter()
                .find(|entry| {
                    entry["kind"] == "picture"
                        && entry["objectId"] == image.object_id
                        && entry["sourcePart"] == image.drawing_part
                })
                .cloned()
                .unwrap_or_else(|| {
                    json!({
                        "objectId": image.object_id, "kind": "picture",
                        "sheetName": sheet.name, "sourcePart": image.drawing_part,
                    })
                });
            drawing["sourceNodeId"] = json!(id);
            drawing["sourceLocators"] = json!(anchors);
            drawings.push(drawing);
            if image.asset_name.is_none() && !omit_images {
                images.push(id);
            }
        }
        for (index, object) in sheet
            .drawing_objects
            .iter()
            .filter(|entry| entry["kind"] != "picture")
            .enumerate()
        {
            let mut object = object.clone();
            let id = format!("s{}-drawing{}", sheet.order, index + 1);
            let kind = match object["kind"].as_str() {
                Some("connector") => "Connector",
                Some("group") => "Group",
                Some("chart") => "Chart",
                _ => "Shape",
            };
            nodes.push(json!({ "nodeId": id, "kind": kind, "sheetName": sheet.name,
                "sourcePart": object["sourcePart"], "sourceLocators": object["sourceLocators"] }));
            object["sourceNodeId"] = json!(id);
            drawings.push(object);
        }
        manifest.push(
            json!({"originalSheetName": sheet.name, "partitionId": partition,
            "path": format!("sheets/{file}"), "cellRanges": ranges}),
        );
    }
    (manifest, nodes, drawings, formulas, images)
}

fn report(
    source: &str,
    policy: ContentPolicy,
    workbook: &Workbook,
    formulas: Vec<String>,
    images: Vec<String>,
) -> Value {
    let totals = &workbook.counts;
    let counts = [
        ("sheets", totals.sheets),
        ("cells", totals.cells),
        ("tables", (0, 0)),
        ("images", totals.images),
        ("drawings", totals.drawings),
        (
            "source_drawing_objects",
            (
                totals.images.0 + totals.drawings.0,
                totals.images.1 + totals.drawings.1,
            ),
        ),
        ("comments", totals.comments),
        ("formulas", totals.formulas),
    ];
    let counts = counts.map(|(kind, (recognized, included))| json!({
        "kind": kind, "recognized": recognized, "included": included, "excludedByPolicy": recognized - included,
    }));
    let issues = workbook
        .diagnostics
        .iter()
        .map(|entry| {
            json!({
                "code": entry["code"], "severity": entry["severity"], "reason": entry["message"],
            })
        })
        .collect::<Vec<_>>();
    json!({
        "schemaVersion": "1.0", "sourceName": source, "outputFormat": "markdown-review",
        "contentPolicy": policy.as_str(), "counts": counts, "issues": issues,
        "imagesNotWritten": images, "formulaCellsWithoutCachedValues": formulas,
        "capabilities": {"formulas": "cached values only", "worksheetLayout": "native Rust worksheet layout"},
        "accountingBasis": "Counts describe recognized extracted objects and content-policy selection. They are not proof that all source content was parsed or compared with the original.",
    })
}
