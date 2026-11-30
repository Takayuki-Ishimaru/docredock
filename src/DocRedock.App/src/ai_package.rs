use crate::{
    ai_package_read::safe_package_path, checked_sheet_selection, office, output_path,
    persist_output, read_document_bytes_with_options, read_input, render,
    restore::move_new_directory, word_revisions::RevisionReport, Block, ContentPolicy, Document,
    DocumentProjection, Error, Exported, Format, ReadOptions, MAX_FILE_BYTES, VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::Path,
};

const MAX_PARTS: usize = 10_000;
// Keep cell identities and addresses, including reused header cells, within the
// verified reader's 32 MiB source-index JSON limit.
const MAX_INDEXED_TABLE_CELLS: usize = 350_000;

mod table_rows;

pub fn export_ai_package(
    source: &Path,
    directory: &Path,
    allow_pdf: bool,
    overwrite: bool,
    target_chars: usize,
) -> Result<Exported, Error> {
    let output = output_path(source, directory, ".ai.zip")?;
    export_ai_package_to(source, &output, allow_pdf, overwrite, target_chars)
}

pub fn export_ai_package_to(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    target_chars: usize,
) -> Result<Exported, Error> {
    export_ai_package_to_with_options(
        source,
        output_path,
        allow_pdf,
        overwrite,
        target_chars,
        &[],
        false,
    )
}

pub fn export_ai_package_to_with_options(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    target_chars: usize,
    sheets: &[String],
    table_row_blocks: bool,
) -> Result<Exported, Error> {
    export_with_projection_options(
        source,
        output_path,
        allow_pdf,
        overwrite,
        ProjectionOptions {
            sheets,
            target_chars,
            table_row_blocks,
            token_estimate_multiplier: 1.0,
            sanitized: false,
            ocr: None,
            folder: false,
        },
    )
    .map(|(export, _)| export)
}

/// Writes a complete package directory, failing if the output already exists.
pub fn export_ai_package_directory_to_with_options(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    target_chars: usize,
    sheets: &[String],
    table_row_blocks: bool,
) -> Result<Exported, Error> {
    export_with_projection_options(
        source,
        output_path,
        allow_pdf,
        false,
        ProjectionOptions {
            sheets,
            target_chars,
            table_row_blocks,
            token_estimate_multiplier: 1.0,
            sanitized: false,
            ocr: None,
            folder: true,
        },
    )
    .map(|(export, _)| export)
}

pub struct ProjectionOptions<'a> {
    pub sheets: &'a [String],
    pub target_chars: usize,
    pub table_row_blocks: bool,
    pub token_estimate_multiplier: f64,
    pub sanitized: bool,
    pub ocr: Option<(&'a str, bool)>,
    pub folder: bool,
}

/// Exports a readable AI package and reports whether PDF OCR produced the text.
pub fn export_with_projection_options(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    options: ProjectionOptions<'_>,
) -> Result<(Exported, bool), Error> {
    let policy = if options.sanitized {
        ContentPolicy::Sanitized
    } else {
        ContentPolicy::Visible
    };
    export_with_read_options(
        source,
        output_path,
        allow_pdf,
        overwrite,
        options,
        ReadOptions {
            content_policy: policy,
            ..ReadOptions::default()
        },
    )
    .map(|result| (result.export, result.ocr_used))
}

pub struct PackageProjection {
    pub export: Exported,
    pub ocr_used: bool,
    pub diagnostics: Vec<Value>,
    pub revisions: RevisionReport,
    pub size: PackageSize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageSize {
    pub format: Format,
    pub part_count: usize,
    pub document_characters: usize,
    pub total_part_characters: usize,
    pub maximum_part_characters: usize,
    pub exceeding_parts: usize,
    pub target_characters: usize,
}

/// Estimates the package's UTF-16 character counts with OCR disabled.
/// The estimate uses the same projection and section boundaries as an export.
pub fn preview_with_read_options(
    source: &Path,
    allow_pdf: bool,
    options: ProjectionOptions<'_>,
    read_options: ReadOptions,
) -> Result<PackageSize, Error> {
    prepare_package(
        source,
        None,
        allow_pdf,
        ProjectionOptions {
            ocr: None,
            ..options
        },
        read_options,
    )
    .map(|package| package.size)
}

pub fn export_with_read_options(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    options: ProjectionOptions<'_>,
    read_options: ReadOptions,
) -> Result<PackageProjection, Error> {
    let PreparedPackage {
        writer,
        size,
        ocr_used,
        diagnostics,
        revisions,
    } = prepare_package(source, Some(output_path), allow_pdf, options, read_options)?;
    let bytes_written = writer.finish(source, output_path, overwrite)?;
    Ok(PackageProjection {
        export: Exported {
            output_path: output_path.to_owned(),
            format: size.format,
            bytes_written,
        },
        ocr_used,
        diagnostics,
        revisions,
        size,
    })
}

struct PreparedPackage {
    writer: PackageWriter,
    size: PackageSize,
    ocr_used: bool,
    diagnostics: Vec<Value>,
    revisions: RevisionReport,
}

fn prepare_package(
    source: &Path,
    output_path: Option<&Path>,
    allow_pdf: bool,
    options: ProjectionOptions<'_>,
    read_options: ReadOptions,
) -> Result<PreparedPackage, Error> {
    let ProjectionOptions {
        sheets,
        target_chars,
        table_row_blocks,
        token_estimate_multiplier,
        sanitized: _,
        ocr,
        folder,
    } = options;
    let policy = read_options.content_policy;
    let sanitized = policy == ContentPolicy::Sanitized;
    if sanitized && ocr.is_some_and(|(_, forced)| forced) {
        return Err(Error::Unsupported(
            "Sanitized export excludes OCR-derived text.",
        ));
    }
    let ocr = ocr.filter(|_| !sanitized);
    if !(128..=1_000_000).contains(&target_chars) {
        return Err(Error::InvalidInput(
            "Part size must be between 128 and 1000000 characters.",
        ));
    }
    if !supports_token_estimate_multiplier(token_estimate_multiplier) {
        return Err(Error::InvalidInput(
            "Token estimate multiplier must be a number between 1 and 100.",
        ));
    }
    let selection = checked_sheet_selection(sheets)?;
    let bytes = read_input(source, MAX_FILE_BYTES)?;
    let source_hash = output_path.map(|_| hash(&bytes));
    let mut xlsx_source_rows = Vec::new();
    let (projection, section_numbers, ocr_used) = if let Some((language, true)) = ocr {
        if policy.includes_hidden()
            || !allow_pdf
            || !sheets.is_empty()
            || table_row_blocks
            || !bytes.starts_with(b"%PDF-")
        {
            return Err(Error::InvalidInput(
                "Explicit OCR in an AI package requires PDF input and allow_pdf.",
            ));
        }
        let document = crate::ocr::read_scanned_pdf_bytes(bytes, language, |_, _, _| {})?;
        let numbers = (1..=document.sections.len()).collect();
        (DocumentProjection::from_document(document), numbers, true)
    } else {
        let mut projection = if table_row_blocks && bytes.starts_with(b"PK\x03\x04") {
            let (archive, format) = crate::open_office(&bytes)?;
            if format != Format::Xlsx {
                return Err(Error::InvalidInput(
                    "Worksheet row blocks require XLSX input.",
                ));
            }
            let (projection, rows) =
                office::read_xlsx_with_source_rows(archive, &selection, read_options)
                    .map_err(Error::InvalidDocument)?;
            xlsx_source_rows = rows;
            projection
        } else {
            read_document_bytes_with_options(&bytes, allow_pdf, &selection, read_options)?
        };
        if let Some((language, false)) = ocr.filter(|_| {
            projection.hidden_items == 0 && crate::ocr::needs_pdf_ocr(&projection.document)
        }) {
            let document = crate::ocr::read_scanned_pdf_bytes(bytes, language, |_, _, _| {})?;
            let numbers = (1..=document.sections.len()).collect();
            (DocumentProjection::from_document(document), numbers, true)
        } else {
            let numbers = if selection.is_empty() {
                (1..=projection.document.sections.len()).collect()
            } else {
                workbook_section_numbers(&bytes, &projection.document, policy.includes_hidden())?
            };
            let ocr_used = crate::apply_office_ocr(
                &bytes,
                &mut projection,
                policy,
                ocr.map(|(language, _)| language),
            )?;
            (projection, numbers, ocr_used)
        }
    };
    let diagnostics = projection.diagnostics(read_options.revisions);
    let hidden_items = projection.hidden_items;
    let revisions = projection.revisions;
    let document = projection.document;
    if table_row_blocks && document.format != Format::Xlsx {
        return Err(Error::InvalidInput(
            "Worksheet row blocks require XLSX input.",
        ));
    }
    let markdown = render::markdown(&document)?;
    let directory = output_path.map(|path| {
        path.parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    });
    let mut package = PackageWriter::new(directory, folder, token_estimate_multiplier)?;
    package.add("document.md", markdown.as_bytes())?;
    let review = if ocr_used {
        "# Review the source\n\nThe Rust projection uses OCR to recognize text from rendered PDF pages. Compare each part with its original page before sharing.\n"
    } else {
        "# Review the source\n\nThe Rust projection extracts text and tables. Compare the parts with the original for graphics, layout, and content outside supported visibility rules before sharing.\n"
    };
    let mut review = review.to_owned();
    let mut report_diagnostics = diagnostics.clone();
    report_diagnostics.push(json!({
        "code": if ocr_used { "RustOcrProjection" } else { "RustTextProjection" },
        "severity": "warning", "count": 1
    }));
    if hidden_items > 0 {
        review.push_str(
            "\nHidden content is included. Review the sharing scope before sending this package.\n",
        );
    }
    if revisions.sharing_required(read_options.revisions) {
        review.push_str("\nRevision markup is included. Review tracked changes and deleted text before sharing.\n");
    }
    package.add("review.md", review.as_bytes())?;
    package.add(
        "report.json",
        &json_bytes(&json!({
            "schema_version": "1.2",
            "summary": { "review_items_detected": true, "hidden_content_included": hidden_items > 0 },
            "review": { "required": true },
            "sharing_review": revisions.as_json(read_options.revisions),
            "diagnostics": report_diagnostics
        }))?,
    )?;
    let mut locations = Vec::new();
    let mut parts = Vec::new();
    let mut index = Vec::new();
    for (section_index, (section, number)) in
        document.sections.iter().zip(section_numbers).enumerate()
    {
        crate::cancellation::checkpoint()?;
        let label = section.title.as_deref().unwrap_or("Document");
        let source_id = format!("source-{number:04}");
        let mut section_location = json!({
            "id": &source_id, "partition_id": format!("section-{number:04}"), "label": label,
        });
        match document.format {
            Format::Pdf => section_location["page_number"] = location_number(label, "Page ")?,
            Format::Pptx => section_location["slide_number"] = location_number(label, "Slide ")?,
            Format::Xlsx => section_location["sheet_name"] = json!(label),
            Format::Docx => (),
        }
        let mut chunk = String::new();
        let mut fragments = Vec::new();
        let mut length = 0;
        let mut fragment = String::new();
        let mut heading = String::new();
        if let Some(title) = &section.title {
            render::write_heading(&mut heading, title);
        }
        let heading_units = heading.encode_utf16().count();
        let mut added_row_blocks = false;
        for (block_idx, block) in section.blocks.iter().enumerate() {
            fragment.clear();
            if !render::write_block(&mut fragment, block)? {
                continue;
            }
            let unit = fragment.encode_utf16().count();
            let split_table = table_row_blocks
                && matches!(block, Block::Table(rows) if rows.len() > 1)
                && unit + heading_units > target_chars;
            if !fragments.is_empty() && (length + unit > target_chars || split_table) {
                package.add_part(
                    &mut parts,
                    &mut index,
                    &source_id,
                    &mut chunk,
                    &mut fragments,
                    target_chars,
                )?;
                length = 0;
            }
            let node_id = if ocr_used {
                format!("ocr-p{number}-b{}", block_idx + 1)
            } else {
                format!("s{number}-b{}", block_idx + 1)
            };
            if split_table {
                package.add_table_row_parts(
                    &mut parts,
                    &mut index,
                    &source_id,
                    &heading,
                    &fragment,
                    &node_id,
                    target_chars,
                    xlsx_source_rows
                        .get(section_index)
                        .map_or(&[], Vec::as_slice),
                )?;
                added_row_blocks = true;
                continue;
            }
            if chunk.is_empty() {
                chunk.push_str(&heading);
                length = heading_units;
            }
            chunk.push_str(&fragment);
            length += unit;
            fragments.push(node_id);
        }
        let added_parts = added_row_blocks || !fragments.is_empty();
        if !fragments.is_empty() {
            package.add_part(
                &mut parts,
                &mut index,
                &source_id,
                &mut chunk,
                &mut fragments,
                target_chars,
            )?;
        }
        if added_parts {
            locations.push(section_location);
        }
    }
    if let Some(source_hash) = source_hash {
        package.add(
            "source-index.json",
            &json_bytes(&json!({"schema_version": "1.0", "parts": index}))?,
        )?;
        let manifest = json_bytes(&json!({
            "schema_version": "2.2",
            "generator_version": VERSION,
            "source": {
                "file_name": source.file_name().unwrap_or_default().to_string_lossy(),
                "sha256": source_hash,
                "format": document.format.as_str(),
            },
            "content_policy": policy.as_str(),
            "visual_inference": read_options.visual_inference.as_str(),
            "table_row_blocks": table_row_blocks,
            "target_characters": target_chars,
            "token_estimate_multiplier": token_estimate_multiplier,
            "document": "document.md",
            "review": "review.md",
            "report": "report.json",
            "source_index": "source-index.json",
            "locations": locations,
            "parts": parts,
            "files": package.files,
        }))?;
        package.write("manifest.json", &manifest)?;
    }
    Ok(PreparedPackage {
        size: PackageSize {
            format: document.format,
            part_count: parts.len(),
            document_characters: markdown.encode_utf16().count(),
            total_part_characters: package.total_part_characters,
            maximum_part_characters: package.maximum_part_characters,
            exceeding_parts: package.exceeding_parts,
            target_characters: target_chars,
        },
        writer: package,
        ocr_used,
        diagnostics,
        revisions,
    })
}

fn workbook_section_numbers(
    bytes: &[u8],
    document: &Document,
    include_hidden: bool,
) -> Result<Vec<usize>, Error> {
    let (archive, _) = crate::open_office(bytes)?;
    let inventory = crate::office::source_sheet_names(archive).map_err(Error::InvalidDocument)?;
    let sheets = inventory
        .as_array()
        .ok_or(Error::InvalidInput("Worksheet inventory is unavailable."))?;
    let positions: HashMap<_, _> = sheets
        .iter()
        .filter(|sheet| include_hidden || sheet["hidden"] == false)
        .filter_map(|sheet| sheet["name"].as_str())
        .enumerate()
        .map(|(index, name)| (name, index + 1))
        .collect();
    document
        .sections
        .iter()
        .map(|section| {
            section
                .title
                .as_deref()
                .and_then(|title| positions.get(title).copied())
                .ok_or(Error::InvalidInput(
                    "Worksheet source anchor is unavailable.",
                ))
        })
        .collect()
}

fn location_number(label: &str, prefix: &str) -> Result<Value, Error> {
    label
        .strip_prefix(prefix)
        .and_then(|value| value.parse::<usize>().ok())
        .map(|value| json!(value))
        .ok_or_else(|| {
            Error::InvalidDocument("The projection is missing a source page number.".into())
        })
}

enum PackageDestination {
    Zip(zip::ZipWriter<fs::File>, tempfile::NamedTempFile),
    Folder(tempfile::TempDir),
    Preview,
}

struct PackageWriter {
    target: PackageDestination,
    files: Vec<Value>,
    bytes: u64,
    token_estimate_multiplier: f64,
    total_part_characters: usize,
    maximum_part_characters: usize,
    exceeding_parts: usize,
    indexed_table_count: usize,
    remaining_indexed_cells: usize,
}

impl PackageWriter {
    fn new(
        directory: Option<&Path>,
        folder: bool,
        token_estimate_multiplier: f64,
    ) -> Result<Self, Error> {
        if let Some(directory) = directory {
            fs::create_dir_all(directory)?;
        }
        let target = if let Some(directory) = directory.filter(|_| folder) {
            let slot = tempfile::Builder::new()
                .prefix(".docredock-ai-")
                .tempdir_in(directory)?;
            fs::create_dir(slot.path().join("package"))?;
            PackageDestination::Folder(slot)
        } else if let Some(directory) = directory {
            let temp = tempfile::NamedTempFile::new_in(directory)?;
            PackageDestination::Zip(zip::ZipWriter::new(temp.reopen()?), temp)
        } else {
            PackageDestination::Preview
        };
        Ok(Self {
            target,
            files: Vec::new(),
            bytes: 0,
            token_estimate_multiplier,
            total_part_characters: 0,
            maximum_part_characters: 0,
            exceeding_parts: 0,
            indexed_table_count: 0,
            remaining_indexed_cells: MAX_INDEXED_TABLE_CELLS,
        })
    }

    fn finish(self, source: &Path, path: &Path, overwrite: bool) -> Result<u64, Error> {
        match self.target {
            PackageDestination::Zip(zip, temp) => {
                zip.finish().map_err(invalid)?;
                temp.as_file().sync_all()?;
                let bytes = temp.as_file().metadata()?.len();
                if bytes > MAX_FILE_BYTES {
                    return Err(Error::Unsupported(
                        "The AI package exceeds the file size limit.",
                    ));
                }
                persist_output(source, path, overwrite, temp)?;
                Ok(bytes)
            }
            PackageDestination::Folder(slot) => {
                crate::cancellation::checkpoint()?;
                move_new_directory(&slot.path().join("package"), path).map_err(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists
                        || fs::symlink_metadata(path).is_ok()
                    {
                        Error::Exists(path.to_owned())
                    } else {
                        Error::Io(error)
                    }
                })?;
                Ok(self.bytes)
            }
            PackageDestination::Preview => Err(Error::InvalidInput("The estimate has no output.")),
        }
    }

    fn add_table_row_parts(
        &mut self,
        parts: &mut Vec<Value>,
        index: &mut Vec<Value>,
        source: &str,
        heading: &str,
        table: &str,
        node: &str,
        target: usize,
        source_rows: &[office::XlsxSourceRow],
    ) -> Result<(), Error> {
        let mut lines = table.trim_end().split_inclusive('\n');
        let header = lines
            .next()
            .and_then(|first| {
                let divider = lines.next()?;
                table.get(..first.len() + divider.len())
            })
            .ok_or(Error::InvalidInput(
                "Worksheet table header is unavailable.",
            ))?;
        let rows: Vec<_> = lines.collect();
        let groups = table_rows::partitions(
            &rows,
            heading.encode_utf16().count() + header.encode_utf16().count(),
            target,
            MAX_PARTS - parts.len(),
        )?;
        let provenance =
            table_rows::TableRows::rectangle(source_rows, rows.len() + 1).filter(|table| {
                groups.len() > 1
                    && table.cell_count(rows.len(), groups.len()) <= self.remaining_indexed_cells
            });
        let table_id = provenance.as_ref().map(|table| {
            self.remaining_indexed_cells -= table.cell_count(rows.len(), groups.len());
            self.indexed_table_count += 1;
            format!("table-{:04}", self.indexed_table_count)
        });
        let first_part = parts.len() + 1;
        let count = groups.len();
        for (position, group) in groups.into_iter().enumerate() {
            let mut chunk = heading.to_owned();
            let mut nodes = vec![node.to_owned()];
            let mut addresses = vec![None];
            let block = provenance.as_ref().zip(table_id.as_ref()).map(|(table, table_id)| {
                let row_range = table.data_range(&group);
                let header_range = table.header_range();
                let repeated = if position > 0 { " (repeated)" } else { "" };
                chunk.push_str(&format!(
                    "table_block: {table_id} {}/{count}; rows {row_range}; header {header_range}{repeated}\n\n",
                    position + 1,
                ));
                for address in table.addresses(&group) {
                    nodes.push(format!("{source}-{address}"));
                    addresses.push(Some(address));
                }
                json!({
                    "table_id": table_id, "index": position + 1, "count": count,
                    "row_range": row_range, "header_range": header_range, "context_range": null,
                    "previous_part": (position > 0).then(|| format!("part-{:04}", first_part + position - 1)),
                    "next_part": (position + 1 < count).then(|| format!("part-{:04}", first_part + position + 1)),
                })
            });
            chunk.push_str(header);
            for row in &rows[group] {
                chunk.push_str(row);
            }
            let part_index = parts.len();
            self.add_part(parts, index, source, &mut chunk, &mut nodes, target)?;
            if let Some(block) = block {
                parts[part_index]["table_block"] = block;
                index[part_index]["sources"][0]["cell_addresses"] = json!(addresses);
            }
        }
        Ok(())
    }

    fn add_part(
        &mut self,
        parts: &mut Vec<Value>,
        index: &mut Vec<Value>,
        source: &str,
        text: &mut String,
        nodes: &mut Vec<String>,
        target: usize,
    ) -> Result<(), Error> {
        if parts.len() >= MAX_PARTS {
            return Err(Error::Unsupported("The AI package has too many parts."));
        }
        let number = parts.len() + 1;
        let path = format!("parts/{number:04}.md");
        let id = format!("part-{number:04}");
        text.truncate(text.trim_end().len());
        text.push('\n');
        self.add(&path, text.as_bytes())?;
        let characters = text.encode_utf16().count();
        self.total_part_characters += characters;
        self.maximum_part_characters = self.maximum_part_characters.max(characters);
        self.exceeding_parts += usize::from(characters > target);
        parts.push(json!({"id": &id, "path": path, "node_count": nodes.len(),
            "source_ids": [source], "exceeds_target": characters > target,
            "estimated_tokens": estimated_tokens(text, self.token_estimate_multiplier),
        }));
        index.push(json!({"id": id, "sources": [{"source_id": source, "node_ids": std::mem::take(nodes)}]}));
        text.clear();
        Ok(())
    }

    fn add(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        self.write(path, data)?;
        if !matches!(self.target, PackageDestination::Preview) {
            self.files
                .push(json!({"path": path, "bytes": data.len(), "sha256": hash(data)}));
        }
        Ok(())
    }

    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        crate::cancellation::checkpoint()?;
        if !safe_package_path(path) {
            return Err(Error::InvalidInput("Unsafe AI package member path."));
        }
        self.bytes = self.bytes.saturating_add(data.len() as u64);
        if self.bytes > MAX_FILE_BYTES {
            return Err(Error::Unsupported(
                "The AI package exceeds the file size limit.",
            ));
        }
        match &mut self.target {
            PackageDestination::Zip(zip, _) => {
                zip.start_file(
                    path,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .map_err(invalid)?;
                zip.write_all(data)?;
            }
            PackageDestination::Folder(slot) => {
                let file = slot.path().join("package").join(path);
                fs::create_dir_all(file.parent().expect("staged package member has a parent"))?;
                let mut file = fs::File::create_new(file)?;
                file.write_all(data)?;
                file.sync_all()?;
            }
            PackageDestination::Preview => {}
        }
        Ok(())
    }
}

fn json_bytes(value: &Value) -> Result<Vec<u8>, Error> {
    let mut data = serde_json::to_vec_pretty(value).map_err(invalid)?;
    data.push(b'\n');
    Ok(data)
}

fn hash(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes).iter() {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    hex
}

fn invalid(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::InvalidDocument(error.into())
}

pub fn supports_token_estimate_multiplier(value: f64) -> bool {
    (1.0..=100.0).contains(&value)
}

fn estimated_tokens(text: &str, multiplier: f64) -> i32 {
    let (mut ascii, mut digits, mut numbers, mut delimiters, mut other) = (0usize, 0usize, 0, 0, 0);
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            continue;
        }
        numbers += digits.div_ceil(3);
        if ch == '|' || (digits > 0 && matches!(ch, ',' | '.')) {
            delimiters += 1;
        } else if ch.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
        digits = 0;
    }
    let base = ascii.div_ceil(4)
        + numbers
        + digits.div_ceil(3)
        + delimiters
        + (other * 7usize).div_ceil(8);
    (base as f64 * multiplier).ceil().min(f64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::estimated_tokens;

    #[test]
    fn estimates_numeric_runs_table_delimiters_and_extended_characters() {
        assert_eq!(estimated_tokens("abc1234,56|日本", 1.0), 8);
        assert_eq!(estimated_tokens("abc1234,56|日本", 1.1), 9);
        assert_eq!(estimated_tokens("", 2.5), 0);
    }
}
