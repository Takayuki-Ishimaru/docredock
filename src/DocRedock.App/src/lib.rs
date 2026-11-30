use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
};

mod additional_tools;
pub mod agent_integration;
pub mod ai_package;
pub mod ai_package_read;
pub mod cancellation;
pub mod export_inputs;
pub mod export_targets;
pub mod html;
#[path = "../../DocRedock.Native/src/image_dimensions.rs"]
mod image_dimensions;
#[path = "../../DocRedock.Worker/src/input.rs"]
mod input;
pub mod layout;
mod legacy_source_node;
mod markdown_assets;
pub mod markdown_render;
pub mod mcp;
mod model;
mod native_ocr;
pub mod ocr;
mod office;
mod office_ocr;
mod pdf;
mod pdf_raster;
mod pdf_source;
mod render;
pub mod restore;
pub mod roundtrip_export;
mod sheet_drawing;
mod sheet_layout;
pub mod source;
pub mod tools;
pub mod visual_inference;
mod word_layout;
pub mod word_revisions;
mod word_structure;
pub mod workbook_review;

use model::BoxError;
pub use model::{Block, Format, Section};

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_OFFICE_ENTRIES: usize = 50_000;

pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-public-beta");

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    InvalidInput(&'static str),
    InvalidDocument(BoxError),
    Unsupported(&'static str),
    Exists(PathBuf),
}

impl Error {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Io(_) | Self::InvalidInput(_) | Self::Exists(_) => 2,
            Self::InvalidDocument(error) if error.is::<RejectedRevisionPolicy>() => 7,
            Self::InvalidDocument(_) => 3,
            Self::Unsupported(_) => 4,
        }
    }
}

#[derive(Debug)]
struct RejectedRevisionPolicy(&'static str);

impl std::fmt::Display for RejectedRevisionPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for RejectedRevisionPolicy {}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::InvalidInput(message) | Self::Unsupported(message) => f.write_str(message),
            Self::InvalidDocument(error) => write!(f, "The document could not be read: {error}"),
            Self::Exists(path) => write!(f, "Output already exists: {}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::InvalidDocument(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug)]
pub struct Document {
    pub format: Format,
    pub sections: Vec<Section>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ContentPolicy {
    #[default]
    Visible,
    Complete,
    Sanitized,
}

impl ContentPolicy {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "visible" => Some(Self::Visible),
            "complete" => Some(Self::Complete),
            "sanitized" => Some(Self::Sanitized),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Complete => "complete",
            Self::Sanitized => "sanitized",
        }
    }

    pub const fn includes_hidden(self) -> bool {
        matches!(self, Self::Complete)
    }
}

pub struct DocumentProjection {
    pub document: Document,
    pub hidden_items: usize,
    pub revisions: word_revisions::RevisionReport,
}

impl DocumentProjection {
    pub fn from_document(document: Document) -> Self {
        Self {
            document,
            hidden_items: 0,
            revisions: word_revisions::RevisionReport::default(),
        }
    }

    pub fn diagnostics(&self, mode: word_revisions::RevisionMode) -> Vec<serde_json::Value> {
        let mut diagnostics: Vec<_> = hidden_content_diagnostic(self.hidden_items)
            .into_iter()
            .collect();
        let shares_revisions = self.revisions.sharing_required(mode);
        if self.revisions.revisions_present {
            let (severity, message) = if shares_revisions {
                (
                    "warning",
                    "Revision markup is included. Review the sharing scope before sending the output.",
                )
            } else {
                (
                    "information",
                    "Tracked revisions were detected. The final view contains the current document content.",
                )
            };
            diagnostics.push(serde_json::json!({
                "code": "TrackedRevisionsPresent", "severity": severity, "message": message,
            }));
        }
        if shares_revisions && self.revisions.deleted_text_present {
            diagnostics.push(serde_json::json!({
                "code": "DeletedRevisionContentIncluded", "severity": "warning",
                "message": "Revision markup may include deleted text or objects. Review sharing permissions.",
            }));
        }
        if self.revisions.final_table_grid_unresolved {
            diagnostics.push(serde_json::json!({
                "code": "DocxFinalTableGridUnresolved", "severity": "warning",
                "message": "The final table grid could not be resolved. Surviving cells follow in row order. Compare the result with the source.",
            }));
        }
        for code in self
            .document
            .sections
            .iter()
            .flat_map(|section| section.blocks.iter())
            .filter_map(|block| match block {
                Block::Diagram(diagram) => diagram.diagnostic(),
                _ => None,
            })
        {
            if !diagnostics
                .iter()
                .any(|diagnostic| diagnostic["code"] == code)
            {
                diagnostics.push(serde_json::json!({
                    "code": code, "severity": "warning",
                    "message": "Review the native drawing for visual details that could not be projected.",
                }));
            }
        }
        diagnostics
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    pub content_policy: ContentPolicy,
    pub revisions: word_revisions::RevisionMode,
    pub allow_revision_sharing: bool,
    pub visual_inference: visual_inference::VisualInferenceMode,
    pub include_diagrams: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            content_policy: ContentPolicy::Visible,
            revisions: word_revisions::RevisionMode::Final,
            allow_revision_sharing: false,
            visual_inference: visual_inference::VisualInferenceMode::NativeOnly,
            include_diagrams: true,
        }
    }
}

pub fn hidden_content_diagnostic(count: usize) -> Option<serde_json::Value> {
    (count > 0).then(|| serde_json::json!({
        "code": "HiddenContentIncluded", "severity": "warning", "count": count,
        "message": format!("Complete content policy includes {count} hidden or metadata item(s). Review the export before sharing it."),
    }))
}

#[derive(Debug)]
pub struct Exported {
    pub format: Format,
    pub output_path: PathBuf,
    pub bytes_written: u64,
}

/// Detects the document format from the file signature and Office package parts.
pub fn detect_format(source: &Path) -> Result<Option<Format>, Error> {
    let bytes = read_input(source, MAX_FILE_BYTES)?;
    if bytes.starts_with(b"%PDF-") {
        return Ok(Some(Format::Pdf));
    }
    if !bytes.starts_with(b"PK\x03\x04") && !bytes.starts_with(b"PK\x05\x06") {
        return Ok(None);
    }
    let mut archive = open_office_archive(&bytes)?;
    validate_office_probe(&mut archive)?;
    if archive.index_for_name("[Content_Types].xml").is_none() {
        return Ok(None);
    }
    Ok(office_format(&archive))
}

/// Reads the text and tables exposed by the standalone converter.
pub fn read_document(source: &Path, allow_pdf: bool) -> Result<Document, Error> {
    read_document_bytes(&read_input(source, MAX_FILE_BYTES)?, allow_pdf)
}

/// Reads only the named visible worksheets. An empty selection reads all visible worksheets.
pub fn read_document_with_sheets(
    source: &Path,
    allow_pdf: bool,
    sheets: &[String],
) -> Result<Document, Error> {
    let selection = checked_sheet_selection(sheets)?;
    read_document_bytes_with_sheets(&read_input(source, MAX_FILE_BYTES)?, allow_pdf, &selection)
}

pub fn read_document_with_policy(
    source: &Path,
    allow_pdf: bool,
    sheets: &[String],
    content_policy: ContentPolicy,
) -> Result<DocumentProjection, Error> {
    read_document_with_options(
        source,
        allow_pdf,
        sheets,
        ReadOptions {
            content_policy,
            ..ReadOptions::default()
        },
    )
}

pub fn read_document_with_options(
    source: &Path,
    allow_pdf: bool,
    sheets: &[String],
    options: ReadOptions,
) -> Result<DocumentProjection, Error> {
    read_document_with_office_ocr(source, allow_pdf, sheets, options, None)
        .map(|(projection, _)| projection)
}

pub fn read_document_with_office_ocr(
    source: &Path,
    allow_pdf: bool,
    sheets: &[String],
    options: ReadOptions,
    language: Option<&str>,
) -> Result<(DocumentProjection, bool), Error> {
    let selection = checked_sheet_selection(sheets)?;
    let bytes = read_input(source, MAX_FILE_BYTES)?;
    let mut projection = read_document_bytes_with_options(&bytes, allow_pdf, &selection, options)?;
    let ocr_used = apply_office_ocr(&bytes, &mut projection, options.content_policy, language)?;
    Ok((projection, ocr_used))
}

fn apply_office_ocr(
    bytes: &[u8],
    projection: &mut DocumentProjection,
    content_policy: ContentPolicy,
    language: Option<&str>,
) -> Result<bool, Error> {
    let Some(language) = language.filter(|_| content_policy != ContentPolicy::Sanitized) else {
        return Ok(false);
    };
    match office_ocr::append_visible_image_ocr(
        bytes,
        &mut projection.document,
        language,
        content_policy,
    ) {
        Ok(used) => Ok(used),
        Err(error) if cancellation::was_cancelled(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

/// Parses the comma-separated worksheet names accepted by export clients.
pub fn parse_sheet_names(csv: &str) -> Result<Vec<String>, Error> {
    if csv.len() > 64 * 1024 {
        return Err(Error::InvalidInput("The worksheet selection is too large."));
    }
    let names = csv
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if names.is_empty() {
        return Err(Error::InvalidInput("Specify at least one worksheet name."));
    }
    checked_sheet_selection(&names)?;
    Ok(names)
}

fn checked_sheet_selection(sheets: &[String]) -> Result<HashSet<String>, Error> {
    if sheets.len() > 256 {
        return Err(Error::InvalidInput("Select at most 256 worksheets."));
    }
    sheets
        .iter()
        .map(|sheet| {
            let sheet = sheet.trim();
            if sheet.is_empty() || sheet.len() > 1024 || sheet.contains('\0') {
                return Err(Error::InvalidInput("Invalid worksheet name."));
            }
            Ok(sheet_key(sheet))
        })
        .collect()
}

fn sheet_key(name: &str) -> String {
    name.trim()
        .chars()
        .map(|ch| {
            let mut upper = ch.to_uppercase();
            let first = upper.next().unwrap_or(ch);
            if upper.next().is_none() {
                first
            } else {
                ch
            }
        })
        .collect()
}

fn read_input(source: &Path, limit: u64) -> Result<Vec<u8>, Error> {
    cancellation::checkpoint()?;
    let metadata = fs::metadata(source)?;
    if !metadata.is_file() {
        return Err(Error::InvalidInput("Select a regular input file."));
    }
    if metadata.len() > limit {
        return Err(Error::InvalidInput("Input exceeds the file size limit."));
    }
    let file = File::open(source)?;
    if !file.metadata()?.is_file() {
        return Err(Error::InvalidInput("Select a regular input file."));
    }
    let mut data = Vec::new();
    cancellation::reading(file.take(limit + 1)).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(Error::InvalidInput("Input exceeds the file size limit."));
    }
    Ok(data)
}

fn read_document_bytes(data: &[u8], allow_pdf: bool) -> Result<Document, Error> {
    read_document_bytes_with_sheets(data, allow_pdf, &HashSet::new())
}

fn read_document_bytes_with_sheets(
    data: &[u8],
    allow_pdf: bool,
    sheets: &HashSet<String>,
) -> Result<Document, Error> {
    read_document_projection(data, allow_pdf, sheets, ReadOptions::default(), false)
        .map(|projection| projection.document)
}

fn read_document_bytes_with_options(
    data: &[u8],
    allow_pdf: bool,
    sheets: &HashSet<String>,
    options: ReadOptions,
) -> Result<DocumentProjection, Error> {
    read_document_projection(data, allow_pdf, sheets, options, true)
}

fn read_document_projection(
    data: &[u8],
    allow_pdf: bool,
    sheets: &HashSet<String>,
    options: ReadOptions,
    readable: bool,
) -> Result<DocumentProjection, Error> {
    if data.starts_with(b"%PDF-") {
        if !sheets.is_empty() {
            return Err(Error::InvalidInput(
                "Worksheet selection requires XLSX input.",
            ));
        }
        if !allow_pdf {
            return Err(Error::Unsupported("PDF input requires --allow-pdf."));
        }
        if !readable {
            return pdf::read(data).map(DocumentProjection::from_document);
        }
        let (mut document, hidden_included) = pdf::read_with_policy(
            data,
            options.visual_inference,
            options.content_policy.includes_hidden(),
        )?;
        if !options.include_diagrams {
            for section in &mut document.sections {
                section
                    .blocks
                    .retain(|block| !matches!(block, Block::Diagram(_)));
            }
        }
        return Ok(DocumentProjection {
            hidden_items: usize::from(hidden_included),
            ..DocumentProjection::from_document(document)
        });
    }
    let (archive, format) = open_office(data)?;
    if !sheets.is_empty() && format != Format::Xlsx {
        return Err(Error::InvalidInput(
            "Worksheet selection requires XLSX input.",
        ));
    }
    let (sections, hidden_items, revisions) =
        office::read_with_options(archive, format, sheets, options, readable)
            .map_err(Error::InvalidDocument)?;
    Ok(DocumentProjection {
        document: Document { format, sections },
        hidden_items,
        revisions,
    })
}

fn open_office(data: &[u8]) -> Result<(zip::ZipArchive<Cursor<&[u8]>>, Format), Error> {
    cancellation::checkpoint()?;
    if !data.starts_with(b"PK\x03\x04") {
        return Err(Error::Unsupported("Expected DOCX, XLSX, PPTX or PDF."));
    }
    let archive = open_office_archive(data)?;
    let format = office_format(&archive).ok_or(Error::Unsupported(
        "The ZIP file does not contain an Office document.",
    ))?;
    Ok((archive, format))
}

fn open_office_archive(data: &[u8]) -> Result<zip::ZipArchive<Cursor<&[u8]>>, Error> {
    cancellation::checkpoint()?;
    // Check the central directory size before constructing the name index.
    let entry_count =
        zip::unstable::read::ZipIterable::try_new(Cursor::new(data), Default::default())
            .map_err(|error| Error::InvalidDocument(Box::new(error)))?
            .len();
    if entry_count > MAX_OFFICE_ENTRIES {
        return Err(Error::Unsupported(
            "The Office package has too many entries.",
        ));
    }
    let archive = zip::ZipArchive::new(Cursor::new(data))
        .map_err(|error| Error::InvalidDocument(Box::new(error)))?;
    if archive.len() != entry_count {
        return Err(Error::InvalidDocument(
            "The Office package has duplicate entry names.".into(),
        ));
    }
    Ok(archive)
}

fn office_format(archive: &zip::ZipArchive<Cursor<&[u8]>>) -> Option<Format> {
    [
        ("word/document.xml", Format::Docx),
        ("xl/workbook.xml", Format::Xlsx),
        ("ppt/presentation.xml", Format::Pptx),
    ]
    .into_iter()
    .find_map(|(part, format)| archive.index_for_name(part).map(|_| format))
}

fn validate_office_probe(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Result<(), Error> {
    const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
    const MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;
    const MAX_COMPRESSION_RATIO: u64 = 100;
    let mut expanded = 0u64;
    for index in 0..archive.len() {
        cancellation::checkpoint()?;
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| Error::InvalidDocument(Box::new(error)))?;
        let name = entry
            .name()
            .map_err(|error| Error::InvalidDocument(Box::new(error)))?;
        if name.trim().is_empty()
            || name.starts_with(['/', '\\'])
            || name.as_bytes().get(1) == Some(&b':')
            || name.contains('\0')
            || name
                .split(['/', '\\'])
                .any(|part| matches!(part, "." | ".."))
        {
            return Err(Error::InvalidDocument(
                "The Office package contains an unsafe entry path.".into(),
            ));
        }
        let size = entry.size();
        expanded = expanded.saturating_add(size);
        if size > MAX_ENTRY_BYTES
            || expanded > MAX_EXPANDED_BYTES
            || size
                > entry
                    .compressed_size()
                    .saturating_mul(MAX_COMPRESSION_RATIO)
        {
            return Err(Error::Unsupported(
                "The Office package exceeds its expansion limits.",
            ));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct SlideLayout {
    pub slide_number: usize,
    pub svg: String,
}

pub fn read_slide_layouts(source: &Path) -> Result<Vec<SlideLayout>, Error> {
    slide_layouts_bytes(&read_input(source, MAX_FILE_BYTES)?)
}

fn slide_layouts_bytes(bytes: &[u8]) -> Result<Vec<SlideLayout>, Error> {
    let (archive, format) = open_office(bytes)?;
    if format != Format::Pptx {
        return Err(Error::Unsupported(
            "Source layout currently requires a PowerPoint document.",
        ));
    }
    office::slide_layouts(archive).map_err(Error::InvalidDocument)
}

pub fn markdown_path(source: &Path, destination_dir: &Path) -> Result<PathBuf, Error> {
    output_path(source, destination_dir, ".md")
}

fn output_path(source: &Path, destination_dir: &Path, suffix: &str) -> Result<PathBuf, Error> {
    let mut name = source
        .file_stem()
        .ok_or(Error::InvalidInput("The input file needs a file name."))?
        .to_os_string();
    name.push(suffix);
    Ok(destination_dir.join(name))
}

pub fn export_markdown(
    source: &Path,
    destination_dir: &Path,
    allow_pdf: bool,
    overwrite: bool,
) -> Result<Exported, Error> {
    export_with_text(source, destination_dir, allow_pdf, overwrite).map(|(export, _)| export)
}

/// Writes Markdown to an explicitly chosen file.
pub fn export_markdown_to(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
) -> Result<Exported, Error> {
    export_markdown_to_with_sheets(source, output, allow_pdf, overwrite, &[])
}

pub fn export_markdown_to_with_sheets(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
    sheets: &[String],
) -> Result<Exported, Error> {
    let document = read_document_with_sheets(source, allow_pdf, sheets)?;
    export_document_markdown_to(source, output, overwrite, &document).map(|(export, _)| export)
}

fn export_with_text(
    source: &Path,
    destination_dir: &Path,
    allow_pdf: bool,
    overwrite: bool,
) -> Result<(Exported, String), Error> {
    let document = read_document(source, allow_pdf)?;
    export_document_markdown(source, destination_dir, overwrite, &document)
}

pub fn export_document_markdown(
    source: &Path,
    destination_dir: &Path,
    overwrite: bool,
    document: &Document,
) -> Result<(Exported, String), Error> {
    let output_path = markdown_path(source, destination_dir)?;
    export_document_markdown_to(source, &output_path, overwrite, document)
}

pub fn export_document_markdown_to(
    source: &Path,
    output_path: &Path,
    overwrite: bool,
    document: &Document,
) -> Result<(Exported, String), Error> {
    let bundle = markdown_assets::AssetBundle::plan(output_path, document)?;
    let link_prefix = bundle
        .as_ref()
        .map(markdown_assets::AssetBundle::link_prefix)
        .transpose()?;
    let markdown = render::markdown_with_assets(document, link_prefix.as_deref())?;
    if let Some(bundle) = bundle {
        if overwrite {
            ensure_output_can_be_replaced(source, output_path)?;
        } else if output_path.symlink_metadata().is_ok() {
            return Err(Error::Exists(output_path.to_owned()));
        }
        let temporary = stage_output(output_path, markdown.as_bytes())?;
        bundle.publish()?;
        persist_output(source, output_path, overwrite, temporary)?;
    } else {
        write_output(source, output_path, overwrite, markdown.as_bytes())?;
    }
    Ok((
        Exported {
            format: document.format,
            output_path: output_path.to_owned(),
            bytes_written: markdown.len() as u64,
        },
        markdown,
    ))
}

/// Renders the text and tables belonging to one native review page.
pub fn render_section_markdown(section: &Section) -> Result<String, Error> {
    let mut text = String::new();
    if let Some(title) = &section.title {
        render::write_heading(&mut text, title);
    }
    for block in &section.blocks {
        render::write_block(&mut text, block)?;
        render::check_size(&text)?;
    }
    Ok(text)
}

pub fn render_document_markdown(document: &Document) -> Result<String, Error> {
    render::markdown(document)
}

fn write_output(
    source: &Path,
    output_path: &Path,
    overwrite: bool,
    data: &[u8],
) -> Result<(), Error> {
    persist_output(
        source,
        output_path,
        overwrite,
        stage_output(output_path, data)?,
    )
}

fn stage_output(output_path: &Path, data: &[u8]) -> Result<tempfile::NamedTempFile, Error> {
    cancellation::checkpoint()?;
    let directory = output_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().sync_all()?;
    Ok(temporary)
}

fn persist_output(
    source: &Path,
    output_path: &Path,
    overwrite: bool,
    temporary: tempfile::NamedTempFile,
) -> Result<(), Error> {
    if overwrite {
        ensure_output_can_be_replaced(source, output_path)?;
        cancellation::checkpoint()?;
        temporary
            .persist(output_path)
            .map_err(|error| Error::Io(error.error))?;
    } else {
        cancellation::checkpoint()?;
        temporary.persist_noclobber(output_path).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                Error::Exists(output_path.to_owned())
            } else {
                Error::Io(error.error)
            }
        })?;
    }
    Ok(())
}

fn ensure_output_can_be_replaced(source: &Path, output: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(output) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(Error::InvalidInput("The output must be a regular file."));
            }
            if same_file::is_same_file(source, output)? {
                return Err(Error::InvalidInput(
                    "The output would replace the input document.",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
