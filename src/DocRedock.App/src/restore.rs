//! Recovery of the immutable source from a verified DocRedock sidecar.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::Error;

mod editable;
mod editable_inline;
mod pdf_fallback;
mod portable;
pub(crate) use portable::move_new_directory;
mod revision;
pub(crate) mod worksheet;

pub use portable::{
    pack, pack_sidecar_in_place, unpack, unpack_sidecar_in_place, verify, Transported, Verification,
};
pub use revision::{diff, rebase, DiffReport};

pub const SIDECAR_SCHEMA_VERSION: &str = "1.1";

const MAX_MEMBERS: usize = 50_000;
const MAX_MEMBER_BYTES: u64 = 256 * 1024 * 1024;
const MAX_WORKSPACE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_RELATIVE_BYTES: usize = 4096;
const CHECKSUMS: &str = "checksums.json";
const MANIFEST: &str = "manifest.json";
const PROJECTION_MAP: &str = "maps/projection-map.jsonl";
const GRAPH: &str = "graph/index.json";
const ASSET_INDEX: &str = "assets/index.json";
const SLICES: &str = "source/indexes/xml-slices.jsonl";
const REQUIRED_MEMBERS: &[&str] = &[
    MANIFEST,
    PROJECTION_MAP,
    GRAPH,
    ASSET_INDEX,
    "maps/anchor-map.jsonl",
    "reports/export-report.json",
    "reports/export-report.md",
    "reports/provider-report.json",
];

#[derive(Debug)]
pub struct RestoreResult {
    pub output_path: PathBuf,
    pub bytes_written: u64,
    pub fidelity: &'static str,
}

/// Restores the original bytes for an unchanged Markdown projection.
///
/// The companion .drmd can be a directory or a ZIP sidecar. Both inputs are
/// read-only, including on success. Edited projections require editable restore.
pub fn restore_original(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<RestoreResult, Error> {
    restore(markdown, output, overwrite, Mode::Original)
}

/// Restores verified DOCX paragraph text edits or explicit paragraph additions and deletions.
pub fn restore_edited_docx(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<RestoreResult, Error> {
    restore(markdown, output, overwrite, Mode::Word)
}

/// Restores verified DOCX paragraph edits, PPTX shape text edits, and XLSX cell edits.
pub fn restore_edited(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<RestoreResult, Error> {
    restore(markdown, output, overwrite, Mode::Editable)
}

/// Restores original bytes or applies supported, validated Markdown edits.
pub fn restore_auto(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<RestoreResult, Error> {
    restore(markdown, output, overwrite, Mode::Auto)
}

/// Restores verified edits or renders an edited PDF to a new F3 PDF.
pub fn restore_with_render_fallback(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<RestoreResult, Error> {
    restore(markdown, output, overwrite, Mode::AutoFallback)
}

/// Trial-renders an edited PDF when its verified projection requires a fallback.
pub fn preflight_with_render_fallback(markdown: &Path) -> Result<u64, Error> {
    preflight_impl(markdown, Mode::AutoFallback)
}

/// Validates and trial-restores an unchanged or editable projection in a private scratch folder.
pub fn preflight(markdown: &Path) -> Result<u64, Error> {
    preflight_impl(markdown, Mode::Auto)
}

fn preflight_impl(markdown: &Path, mode: Mode) -> Result<u64, Error> {
    let scratch = tempfile::tempdir()?;
    let output = scratch.path().join("trial-restored");
    let result = restore(markdown, Some(&output), false, mode)?;
    Ok(result.bytes_written)
}

pub(crate) fn validate_unsigned_office<R: Read + io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(), Error> {
    editable::validate_unsigned(archive)
}

pub(crate) fn supports_word_structure<R: Read + io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> bool {
    editable::supports_word_structure(archive)
}

pub(crate) fn supports_word_text<R: Read + io::Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    editable::supports_word_text(archive)
}

pub(crate) fn plain_word_projection_line(text: &str) -> Option<String> {
    let content = serde_json::json!({"$kind": "text", "text": text});
    let (line, _) = editable_inline::baseline(&content)?;
    (editable_inline::plain_paragraph(&line)?.as_str() == text).then_some(line)
}

pub(crate) fn xlsx_cell_projection(info: &Value, text: &str) -> Option<String> {
    worksheet::projection_cell(info, text)
}

pub(crate) fn xlsx_has_workbook_root<R: Read + io::Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    matches!(
        editable::package_relationship(archive, "_rels/.rels", "officeDocument"),
        Ok(Some(target)) if matches!(target.as_str(), "xl/workbook.xml" | "/xl/workbook.xml")
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Original,
    Word,
    Editable,
    Auto,
    AutoFallback,
}

struct Projection {
    path: PathBuf,
    bytes: Vec<u8>,
}

fn open_projection(markdown: &Path) -> Result<Projection, Error> {
    require_regular(markdown)?;
    let path = fs::canonicalize(markdown)?;
    let bytes = read_bounded(File::open(&path)?, MAX_METADATA_BYTES)?;
    Ok(Projection { path, bytes })
}

fn projection_sidecar(markdown: &Projection) -> Result<PathBuf, Error> {
    projection_sidecar_path(markdown, false)
}

fn projection_sidecar_path(
    markdown: &Projection,
    allow_missing_leaf: bool,
) -> Result<PathBuf, Error> {
    let markdown_parent = markdown.path.parent().ok_or(Error::InvalidInput(
        "The Markdown file has no parent directory.",
    ))?;
    let front_matter = read_front_matter(&markdown.bytes)?;
    if let Some(reference) = front_matter.get("roundtrip_store") {
        let relative = reference.replace('\\', "/");
        checked_relative_path(&relative)?;
        let path = markdown_parent.join(relative);
        let required = if allow_missing_leaf {
            path.parent().unwrap_or(markdown_parent)
        } else {
            &path
        };
        require_unlinked_path(markdown_parent, required)?;
        Ok(path)
    } else {
        Ok(markdown.path.with_extension("drmd"))
    }
}

struct Workspace {
    sidecar: Sidecar,
    checksum_bytes: Vec<u8>,
    checksums: serde_json::Map<String, Value>,
    manifest: Value,
    source_member: String,
    original_size: u64,
    baseline: VerifiedBaseline,
    projection_changed: bool,
    edited: bool,
}

struct WorkspaceHeader {
    checksum_bytes: Vec<u8>,
    checksums: serde_json::Map<String, Value>,
    manifest: Value,
}

fn verify_workspace(
    mut sidecar: Sidecar,
    markdown: &Projection,
    mode: Option<Mode>,
) -> Result<Workspace, Error> {
    let header = load_workspace_header(&mut sidecar)?;
    verify_workspace_header(sidecar, markdown, mode, header)
}

fn load_workspace_header(sidecar: &mut Sidecar) -> Result<WorkspaceHeader, Error> {
    let checksum_bytes = sidecar.read_metadata(CHECKSUMS)?;
    let Value::Object(checksums) = read_json(&checksum_bytes)? else {
        return Err(invalid("checksums.json is not an object."));
    };
    sidecar.check_inventory(&checksums)?;
    let manifest_bytes = sidecar.read_metadata(MANIFEST)?;
    compare_hash(&digest(&manifest_bytes), &checksums[MANIFEST], MANIFEST)?;
    let manifest = read_json(&manifest_bytes)?;
    if text(&manifest, "schema_version")? != SIDECAR_SCHEMA_VERSION {
        return Err(Error::Unsupported(
            "The DocRedock sidecar schema is unsupported.",
        ));
    }
    Ok(WorkspaceHeader {
        checksum_bytes,
        checksums,
        manifest,
    })
}

fn verify_workspace_header(
    mut sidecar: Sidecar,
    markdown: &Projection,
    mode: Option<Mode>,
    header: WorkspaceHeader,
) -> Result<Workspace, Error> {
    let WorkspaceHeader {
        checksum_bytes,
        checksums,
        manifest,
    } = header;
    let doc_id = text(&manifest, "document_id")?;
    let source = &manifest["source"];
    let source_name = text(source, "file_name")?;
    checked_file_name(source_name)?;
    let source_format = text(source, "format")?;
    let extension = Path::new(source_name)
        .extension()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid("The original file has no extension."))?;
    let stored_extension = extension.to_ascii_lowercase();
    let expected_format = match stored_extension.as_str() {
        "docx" | "docm" => "docx",
        "xlsx" | "xlsm" => "xlsx",
        "pptx" | "pptm" => "pptx",
        "pdf" => "pdf",
        _ => {
            return Err(Error::Unsupported(
                "The original document format is unsupported.",
            ))
        }
    };
    if source_format != expected_format {
        return Err(invalid("The source format and file name do not match."));
    }
    let source_member = format!("source/original.{stored_extension}");
    let original_size = source["size"]
        .as_u64()
        .ok_or_else(|| invalid("The sidecar source size is invalid."))?;
    if sidecar.files.get(&source_member) != Some(&original_size) {
        return Err(invalid(
            "The sidecar original is missing or its size differs from the manifest.",
        ));
    }
    if mode.is_some()
        && (manifest["capabilities"]["byte_restore"] == false
            || manifest["preservation"]["f0_byte_restore"] == false)
    {
        return Err(Error::Unsupported(
            "The sidecar does not support byte-identical restoration.",
        ));
    }
    let projection = &manifest["projection"];
    checked_file_name(text(projection, "file_name")?)?;
    let projection_id = text(projection, "projection_id")?;
    let front_matter = read_front_matter(&markdown.bytes)?;
    if front_matter
        .get("document_id")
        .is_some_and(|value| *value != doc_id)
        || front_matter
            .get("source_format")
            .is_some_and(|value| *value != source_format)
    {
        return Err(invalid(
            "The Markdown projection and sidecar identify different documents.",
        ));
    }
    let integrity = &manifest["integrity"];
    if !is_digest(&integrity["markdown_baseline_sha256"]) {
        return Err(invalid("The sidecar Markdown baseline hash is invalid."));
    }
    let unchanged = hash_matches(
        &digest(&markdown.bytes),
        &integrity["markdown_baseline_sha256"],
    );
    let edited = match mode {
        None | Some(Mode::Original) => false,
        Some(Mode::Auto | Mode::AutoFallback) => !unchanged,
        Some(Mode::Word | Mode::Editable) => true,
    };
    if mode == Some(Mode::Original) && !unchanged {
        return Err(Error::Unsupported(
            "The Markdown projection was edited. Byte-identical restore requires an unchanged projection.",
        ));
    }
    let indexed_slices = manifest["preservation"]["original_slice_indexed"] == true;
    let render_pdf = edited && mode == Some(Mode::AutoFallback) && source_format == "pdf";
    if render_pdf && source["encrypted"] != false {
        return Err(Error::Unsupported("PDF render fallback requires an unencrypted original."));
    }
    if edited && !render_pdf {
        if unchanged {
            return Err(Error::InvalidInput("The Markdown projection has no edits."));
        }
        if (mode == Some(Mode::Word) && stored_extension != "docx")
            || !matches!(stored_extension.as_str(), "docx" | "pptx" | "xlsx")
            || (stored_extension == "docx" && !indexed_slices)
            || manifest["capabilities"]["editable_restore"] != true
            || ["macro_enabled", "encrypted", "signed"]
                .iter()
                .any(|flag| source[*flag] != false)
        {
            return Err(Error::Unsupported(
                "Editable restore requires an unsigned, unencrypted DOCX, PPTX or XLSX with an editable sidecar and verified source anchors.",
            ));
        }
    }
    compare_hash(
        text(source, "sha256")?,
        &checksums[&source_member],
        &source_member,
    )?;

    let mut required = REQUIRED_MEMBERS.to_vec();
    let adapter = manifest["providers"]["format_adapter"]["id"]
        .as_str()
        .unwrap_or("docredock.adapter.none");
    if source_format != "pdf" && adapter != "docredock.adapter.none" {
        required.extend([
            "source/indexes/package-index.json",
            "source/indexes/relationship-graph.json",
        ]);
    }
    if indexed_slices {
        required.push(SLICES);
    }
    for name in required {
        if !checksums.contains_key(name) {
            return Err(invalid(format!(
                "Required sidecar member is missing: {name}."
            )));
        }
    }
    for (path, key) in [
        (GRAPH, "baseline_graph_sha256"),
        (PROJECTION_MAP, "projection_map_sha256"),
        (ASSET_INDEX, "asset_index_sha256"),
    ] {
        compare_hash(text(integrity, key)?, &checksums[path], path)?;
    }
    if indexed_slices {
        compare_hash(
            text(integrity, "raw_slice_index_sha256")?,
            &checksums[SLICES],
            SLICES,
        )?;
    }
    let baseline = verify_members(&mut sidecar, &checksums, &manifest, projection_id, edited)?;
    Ok(Workspace {
        sidecar,
        checksum_bytes,
        checksums,
        manifest,
        source_member,
        original_size,
        baseline,
        projection_changed: !unchanged,
        edited,
    })
}

fn restore(
    markdown: &Path,
    output: Option<&Path>,
    overwrite: bool,
    mode: Mode,
) -> Result<RestoreResult, Error> {
    let projection = open_projection(markdown)?;
    let sidecar = Sidecar::open(projection_sidecar(&projection)?)?;
    let Workspace {
        mut sidecar,
        manifest,
        source_member,
        original_size,
        baseline,
        edited,
        ..
    } = verify_workspace(sidecar, &projection, Some(mode))?;
    let Projection {
        path: markdown,
        bytes: markdown_bytes,
    } = projection;
    let markdown_parent = markdown.parent().ok_or(Error::InvalidInput(
        "The Markdown file has no parent directory.",
    ))?;
    let source = &manifest["source"];
    let source_name = text(source, "file_name")?;
    let source_format = text(source, "format")?;
    let extension = Path::new(source_name)
        .extension()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid("The original file has no extension."))?;
    let integrity = &manifest["integrity"];

    let destination = output.map(Path::to_path_buf).unwrap_or_else(|| {
        let mut name = markdown
            .file_stem()
            .unwrap_or(OsStr::new("document"))
            .to_os_string();
        name.push("-restored.");
        name.push(extension);
        markdown_parent.join(name)
    });
    let destination = std::path::absolute(destination)?;
    let historical = source["original_path"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| markdown_parent.join(source_name));
    let mut protected = vec![markdown, historical, sidecar.path.clone()];
    if matches!(sidecar.storage, Storage::Folder) {
        protected.push(sidecar.path.join(&source_member));
    }
    check_destination(&destination, &sidecar.path, &protected, overwrite)?;

    let render_pdf = edited && mode == Mode::AutoFallback && source_format == "pdf";
    let render_body = if render_pdf {
        crate::markdown_render::protect_pdf_fallback_font(&destination)?;
        Some(pdf_fallback::verified_body(
            &markdown_bytes,
            &manifest,
            &baseline.graph,
            baseline.projection_map.as_deref().ok_or_else(|| invalid("PDF projection map is missing."))?,
        )?)
    } else {
        None
    };
    let prepared = if render_pdf {
        None
    } else if let Some(projection_map) = baseline.projection_map {
        let baseline_hash = &integrity["markdown_baseline_sha256"];
        let edits = (source_format != "xlsx")
            .then(|| {
                editable::plan(
                    &markdown_bytes,
                    &baseline.graph,
                    &projection_map,
                    baseline_hash,
                    source_format,
                )
            })
            .transpose()?;
        let mut original = tempfile::tempfile()?;
        copy_original(
            &mut sidecar,
            &source_member,
            source,
            original_size,
            &mut original,
        )?;
        if let Some(edits) = edits {
            Some(editable::prepare(original, edits)?)
        } else {
            Some(worksheet::prepare(
                original,
                &markdown_bytes,
                &baseline.graph,
                &projection_map,
                baseline_hash,
            )?)
        }
    } else {
        None
    };
    let directory = destination.parent().ok_or(Error::InvalidInput(
        "The restore destination has no parent directory.",
    ))?;
    fs::create_dir_all(directory)?;
    let mut staging = tempfile::NamedTempFile::new_in(directory)?;
    if let Some(body) = render_body {
        crate::markdown_render::render_pdf_fallback(body, staging.as_file_mut())?;
    } else if let Some(prepared) = prepared {
        prepared.write(staging.as_file_mut())?;
    } else {
        copy_original(
            &mut sidecar,
            &source_member,
            source,
            original_size,
            staging.as_file_mut(),
        )?;
    }
    let count = staging.as_file().metadata()?.len();
    staging.as_file().sync_all()?;
    check_destination(&destination, &sidecar.path, &protected, overwrite)?;
    if render_pdf {
        crate::markdown_render::protect_pdf_fallback_font(&destination)?;
    }
    crate::cancellation::checkpoint()?;
    if overwrite {
        staging
            .persist(&destination)
            .map_err(|error| Error::Io(error.error))?;
    } else {
        staging.persist_noclobber(&destination).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                Error::Exists(destination.clone())
            } else {
                Error::Io(error.error)
            }
        })?;
    }
    Ok(RestoreResult {
        output_path: destination,
        bytes_written: count,
        fidelity: if render_pdf { "F3" } else if edited { "F1" } else { "F0" },
    })
}

fn copy_original(
    sidecar: &mut Sidecar,
    source_member: &str,
    source: &Value,
    original_size: u64,
    writer: &mut File,
) -> Result<(), Error> {
    let (hash, _) = hash_reader(sidecar.open_member(source_member)?, original_size, writer)?;
    compare_hash(&hash, &source["sha256"], source_member)
}

struct VerifiedBaseline {
    graph: Value,
    projection_map: Option<Vec<u8>>,
}

fn verify_members(
    sidecar: &mut Sidecar,
    checksums: &serde_json::Map<String, Value>,
    manifest: &Value,
    projection_id: &str,
    edited: bool,
) -> Result<VerifiedBaseline, Error> {
    let mut graph = None;
    let mut contributions = None;
    let mut projection_map = None;
    let mut assets = None;
    let mut ocr_statuses = HashMap::new();
    for (name, expected) in checksums {
        let is_ocr = name.strip_prefix("derived/ocr/").is_some_and(|tail| {
            !tail.contains('/') && tail.to_ascii_lowercase().ends_with(".json")
        });
        match name.as_str() {
            MANIFEST => continue, // The bytes used to select the source were already verified.
            GRAPH | PROJECTION_MAP | ASSET_INDEX => {
                let content = sidecar.read_metadata(name)?;
                compare_hash(&digest(&content), expected, name)?;
                match name.as_str() {
                    GRAPH => graph = Some(read_json(&content)?),
                    PROJECTION_MAP => {
                        contributions = Some(read_contributions(&content, projection_id)?);
                        if edited {
                            projection_map = Some(content);
                        }
                    }
                    _ => assets = Some(read_json(&content)?),
                }
            }
            _ if is_ocr => {
                let content = sidecar.read_metadata(name)?;
                compare_hash(&digest(&content), expected, name)?;
                let result = read_json(&content)?;
                let status = text(&result, "status")?.to_ascii_lowercase();
                *ocr_statuses.entry(status).or_insert(0u64) += 1;
            }
            _ => {
                let size = sidecar.files[name];
                let (actual, _) = hash_reader(sidecar.open_member(name)?, size, &mut io::sink())?;
                compare_hash(&actual, expected, name)?;
            }
        }
    }
    let graph = graph.ok_or_else(|| invalid("The sidecar graph is missing."))?;
    let contributions =
        contributions.ok_or_else(|| invalid("The sidecar projection map is missing."))?;
    let assets = assets.ok_or_else(|| invalid("The sidecar asset index is missing."))?;
    verify_graph(&graph, &contributions, manifest)?;
    let asset_records = assets["assets"]
        .as_array()
        .ok_or_else(|| invalid("The sidecar asset index is invalid."))?;
    let mut asset_names = HashSet::new();
    for asset in asset_records {
        let name = text(asset, "file_name")?;
        checked_file_name(name)?;
        if !asset_names.insert(name.to_lowercase()) {
            return Err(invalid("The sidecar asset index has duplicate names."));
        }
        let relative = format!("assets/{name}");
        if asset["size"]
            .as_u64()
            .zip(sidecar.files.get(&relative))
            .is_none_or(|(declared, actual)| declared != *actual)
        {
            return Err(invalid(format!(
                "The sidecar asset size differs from the index: {relative}."
            )));
        }
        compare_hash(text(asset, "sha256")?, &checksums[&relative], &relative)?;
    }
    let status_summary = &manifest["ocr"]["status_summary"];
    for status in [
        "completed",
        "not_required",
        "skipped_by_policy",
        "skipped_by_budget",
        "unavailable",
        "failed",
    ] {
        let count = status_summary[status].as_u64().unwrap_or(0);
        if ocr_statuses.get(status).copied().unwrap_or(0) != count {
            return Err(invalid(
                "The sidecar OCR summary differs from the per-item results.",
            ));
        }
    }
    Ok(VerifiedBaseline {
        graph,
        projection_map,
    })
}

fn read_contributions(data: &[u8], expected_id: &str) -> Result<HashSet<String>, Error> {
    let text_data = std::str::from_utf8(data).map_err(|error| invalid(error.to_string()))?;
    let mut ids = HashSet::new();
    for line in text_data
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let entry = read_json(line.as_bytes())?;
        if text(&entry, "projection_id")? != expected_id {
            return Err(invalid(
                "The sidecar projection map does not match projection_id.",
            ));
        }
        if let Some(node) = entry["node_id"].as_str().filter(|id| !id.trim().is_empty()) {
            ids.insert(node.to_owned());
        }
    }
    Ok(ids)
}

fn verify_graph(
    graph: &Value,
    contributions: &HashSet<String>,
    manifest: &Value,
) -> Result<(), Error> {
    if graph["document_id"]
        .as_str()
        .is_some_and(|id| Some(id) != manifest["document_id"].as_str())
    {
        return Err(invalid(
            "The sidecar graph and manifest identify different documents.",
        ));
    }
    let complete = manifest["projection"]["content_policy"] == "complete";
    let mut all_nodes = HashSet::new();
    if let Some(partitions) = graph["partitions"].as_array() {
        for partition in partitions {
            let Some(nodes) = partition["nodes"].as_array() else {
                continue;
            };
            for node in nodes {
                let id = text(node, "id")?;
                if !all_nodes.insert(id) {
                    return Err(invalid("The sidecar graph has duplicate node identities."));
                }
                let omitted = matches!(node["layer"].as_str(), Some("hidden" | "metadata"))
                    || matches!(node["kind"].as_str(), Some("comment" | "revision"));
                if (complete || !omitted) && !contributions.contains(id) {
                    return Err(invalid(format!(
                        "The sidecar projection map omits node '{id}'."
                    )));
                }
            }
        }
    } else if !graph["parts"].is_array() {
        return Err(invalid(
            "The sidecar graph does not contain a document or index.",
        ));
    }
    if contributions
        .iter()
        .any(|id| !all_nodes.contains(id.as_str()))
    {
        return Err(invalid(
            "The sidecar projection map refers to an unknown baseline node.",
        ));
    }
    Ok(())
}

enum Storage {
    Folder,
    Zip(Box<zip::ZipArchive<File>>),
}

struct Sidecar {
    path: PathBuf,
    storage: Storage,
    files: BTreeMap<String, u64>,
}

impl Sidecar {
    fn open(path: PathBuf) -> Result<Self, Error> {
        let meta = fs::symlink_metadata(&path)?;
        if is_link(&meta) {
            return Err(invalid(
                "A sidecar may not be a symbolic link or reparse point.",
            ));
        }
        let path = fs::canonicalize(path)?;
        let mut files = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut expanded = 0;
        let storage = if meta.is_dir() {
            let mut parents = vec![(path.clone(), String::new(), 0)];
            while let Some((directory, prefix, depth)) = parents.pop() {
                if depth >= MAX_DEPTH {
                    return Err(invalid("The sidecar nesting limit was exceeded."));
                }
                for entry in fs::read_dir(directory)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name = name
                        .to_str()
                        .ok_or_else(|| invalid("The sidecar has a non-UTF-8 name."))?;
                    checked_file_name(name)?;
                    let relative = format!("{prefix}{name}");
                    remember_name(&mut seen, &relative)?;
                    let metadata = fs::symlink_metadata(entry.path())?;
                    if is_link(&metadata) {
                        return Err(invalid(format!(
                            "Sidecar member is a symbolic link: {relative}."
                        )));
                    }
                    if metadata.is_dir() {
                        parents.push((entry.path(), format!("{relative}/"), depth + 1));
                    } else if metadata.is_file() {
                        add_member(&mut files, &mut expanded, relative, metadata.len())?;
                    } else {
                        return Err(invalid(format!(
                            "Sidecar member is not a regular file: {relative}."
                        )));
                    }
                }
            }
            Storage::Folder
        } else if meta.is_file() && meta.len() <= MAX_WORKSPACE_BYTES {
            let mut file = File::open(&path)?;
            let count = zip::unstable::read::ZipIterable::try_new(&mut file, Default::default())
                .map_err(|error| invalid(error.to_string()))?
                .len();
            if count > MAX_MEMBERS {
                return Err(invalid("The sidecar has too many ZIP members."));
            }
            let mut archive =
                zip::ZipArchive::new(file).map_err(|error| invalid(error.to_string()))?;
            if archive.len() != count {
                return Err(invalid("The sidecar contains duplicate ZIP member names."));
            }
            for index in 0..archive.len() {
                let entry = archive
                    .by_index_raw(index)
                    .map_err(|error| invalid(error.to_string()))?;
                let name = entry.name().map_err(|error| invalid(error.to_string()))?;
                let relative = name.strip_suffix('/').unwrap_or(&name);
                checked_relative_path(relative)?;
                remember_name(&mut seen, relative)?;
                if entry.is_symlink() || entry.encrypted() {
                    return Err(invalid(format!(
                        "Unsupported sidecar ZIP member: {relative}."
                    )));
                }
                if entry.is_dir() {
                    continue;
                }
                if entry.size() > entry.compressed_size().saturating_mul(100) {
                    return Err(invalid(format!(
                        "Sidecar compression-ratio limit exceeded: {relative}."
                    )));
                }
                if name.as_ref() != relative {
                    return Err(invalid(format!(
                        "Sidecar ZIP member path is not canonical: {relative}."
                    )));
                }
                add_member(&mut files, &mut expanded, relative.to_owned(), entry.size())?;
            }
            Storage::Zip(Box::new(archive))
        } else {
            return Err(invalid(
                "The sidecar is not a supported directory or ZIP file.",
            ));
        };
        Ok(Self {
            path,
            storage,
            files,
        })
    }

    fn check_inventory(&self, checksums: &serde_json::Map<String, Value>) -> Result<(), Error> {
        if self.files.len() != checksums.len() + 1 {
            return Err(invalid(
                "The sidecar file inventory differs from checksums.json.",
            ));
        }
        for (name, value) in checksums {
            checked_relative_path(name)?;
            if name == CHECKSUMS || !self.files.contains_key(name) || !is_digest(value) {
                return Err(invalid(format!(
                    "The sidecar checksum or member is invalid: {name}."
                )));
            }
        }
        Ok(())
    }

    fn open_member(&mut self, name: &str) -> Result<Box<dyn Read + '_>, Error> {
        let size = *self
            .files
            .get(name)
            .ok_or_else(|| invalid(format!("Sidecar member is missing: {name}.")))?;
        match &mut self.storage {
            Storage::Folder => {
                let path = self.path.join(name);
                require_unlinked_path(&self.path, &path)?;
                require_regular(&path)?;
                let real_path = fs::canonicalize(&path)?;
                if !real_path.starts_with(&self.path) {
                    return Err(invalid("A sidecar member resolves outside the workspace."));
                }
                let file = File::open(real_path)?;
                let metadata = file.metadata()?;
                if !metadata.is_file() || metadata.len() != size {
                    return Err(invalid(format!(
                        "The sidecar member changed while it was being read: {name}."
                    )));
                }
                Ok(Box::new(file))
            }
            Storage::Zip(archive) => Ok(Box::new(
                archive
                    .by_name(name)
                    .map_err(|error| invalid(error.to_string()))?,
            )),
        }
    }

    fn read_metadata(&mut self, name: &str) -> Result<Vec<u8>, Error> {
        let size = self
            .files
            .get(name)
            .copied()
            .ok_or_else(|| invalid(format!("Sidecar member is missing: {name}.")))?;
        if size > MAX_METADATA_BYTES {
            return Err(invalid(format!(
                "The sidecar metadata size limit was exceeded: {name}."
            )));
        }
        let data = read_bounded(self.open_member(name)?, size)?;
        if data.len() as u64 != size {
            return Err(invalid(format!(
                "Sidecar member size differs from its inventory: {name}."
            )));
        }
        Ok(data)
    }
}

fn add_member(
    files: &mut BTreeMap<String, u64>,
    expanded: &mut u64,
    name: String,
    size: u64,
) -> Result<(), Error> {
    *expanded = expanded.saturating_add(size);
    if size > MAX_MEMBER_BYTES || *expanded > MAX_WORKSPACE_BYTES {
        return Err(invalid(format!(
            "The sidecar size limit was exceeded: {name}."
        )));
    }
    files.insert(name, size);
    Ok(())
}

fn remember_name(seen: &mut BTreeSet<String>, name: &str) -> Result<(), Error> {
    if name.len() > MAX_RELATIVE_BYTES {
        return Err(invalid(
            "The sidecar relative path length limit was exceeded.",
        ));
    }
    if !seen.insert(name.to_lowercase()) {
        return Err(invalid(format!("Ambiguous sidecar path: {name}.")));
    }
    if seen.len() > MAX_MEMBERS {
        return Err(invalid("The sidecar has too many members."));
    }
    Ok(())
}

fn checked_relative_path(name: &str) -> Result<(), Error> {
    if name.len() > MAX_RELATIVE_BYTES {
        return Err(invalid(
            "The sidecar relative path length limit was exceeded.",
        ));
    }
    let mut count = 0;
    for segment in name.split('/') {
        checked_file_name(segment)?;
        count += 1;
        if count > MAX_DEPTH {
            return Err(invalid("The sidecar nesting limit was exceeded."));
        }
    }
    Ok(())
}

pub(crate) fn checked_file_name(name: &str) -> Result<(), Error> {
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if name.trim().is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            matches!(
                base.strip_prefix(prefix),
                Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
        })
    {
        return Err(invalid(format!("Unsafe sidecar file name: {name:?}.")));
    }
    Ok(())
}

fn require_unlinked_path(base: &Path, path: &Path) -> Result<(), Error> {
    let relative = path
        .strip_prefix(base)
        .map_err(|_| invalid("A sidecar path escapes its root."))?;
    let mut location = base.to_owned();
    for component in relative.components() {
        location.push(component);
        if is_link(&fs::symlink_metadata(&location)?) {
            return Err(invalid(
                "A sidecar path crosses a symbolic link or reparse point.",
            ));
        }
    }
    Ok(())
}

fn require_regular(path: &Path) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(Error::InvalidInput(
            "Expected a regular file without a symbolic link.",
        ));
    }
    Ok(())
}

pub(crate) fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        return metadata.file_attributes() & REPARSE_POINT != 0;
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn check_destination(
    output: &Path,
    sidecar: &Path,
    protected: &[PathBuf],
    overwrite: bool,
) -> Result<(), Error> {
    let path = canonical_future_path(output)?;
    if path
        .ancestors()
        .any(|ancestor| canonical_paths_eq(ancestor, sidecar))
    {
        return Err(Error::InvalidInput(
            "The restore destination is inside the sidecar.",
        ));
    }
    match fs::symlink_metadata(output) {
        Ok(metadata) => {
            if is_link(&metadata) || !metadata.is_file() {
                return Err(Error::InvalidInput(
                    "The restore destination must be a regular file.",
                ));
            }
            for input in protected {
                if path_eq(input, &path)
                    || (is_local_path(input) && existing_same_file(input, &path)?)
                {
                    return Err(Error::InvalidInput(
                        "The restore destination would replace a protected input.",
                    ));
                }
            }
            if !overwrite {
                return Err(Error::Exists(output.to_owned()));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if protected.iter().any(|input| path_eq(input, &path)) {
                return Err(Error::InvalidInput(
                    "The restore destination would replace a protected input.",
                ));
            }
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn canonical_future_path(path: &Path) -> Result<PathBuf, Error> {
    // Keep the leaf lexical after resolving the parent, so a leaf link cannot
    // disguise an attempt to write inside the sidecar.
    let mut pending = vec![path.file_name().ok_or(Error::InvalidInput(
        "The restore destination needs a file name.",
    ))?];
    let mut ancestor = path.parent().ok_or(Error::InvalidInput(
        "The restore destination has no parent directory.",
    ))?;
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut path) => {
                for part in pending.iter().rev() {
                    path.push(part);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                pending.push(ancestor.file_name().ok_or_else(|| Error::Io(error))?);
                ancestor = ancestor
                    .parent()
                    .ok_or(Error::InvalidInput("Invalid restore destination."))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn path_eq(a: &Path, b: &Path) -> bool {
    let a = if is_local_path(a) {
        canonical_future_path(a).unwrap_or_else(|_| a.to_owned())
    } else {
        a.to_owned()
    };
    canonical_paths_eq(&a, b)
}

fn canonical_paths_eq(a: &Path, b: &Path) -> bool {
    if cfg!(windows) || cfg!(target_os = "macos") {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn is_local_path(path: &Path) -> bool {
    // A stored historical path is advisory. Do not probe arbitrary UNC hosts.
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

fn existing_same_file(input: &Path, output: &Path) -> Result<bool, Error> {
    match same_file::is_same_file(input, output) {
        Ok(same) => Ok(same),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn read_front_matter(data: &[u8]) -> Result<HashMap<&str, &str>, Error> {
    let text = std::str::from_utf8(data).map_err(|error| invalid(error.to_string()))?;
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let mut fields = HashMap::new();
    if lines.next().is_none_or(|line| line.trim() != "---") {
        return Ok(fields);
    }
    for line in lines.take(256) {
        if line.trim() == "---" {
            return Ok(fields);
        }
        if let Some((name, value)) = line.split_once(':') {
            if fields.insert(name.trim(), value.trim()).is_some() {
                return Err(invalid("The Markdown front matter has duplicate keys."));
            }
        }
    }
    Err(invalid("The Markdown front matter is incomplete."))
}

fn read_bounded(reader: impl Read, size: u64) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    crate::cancellation::reading(reader.take(size + 1)).read_to_end(&mut data)?;
    if data.len() as u64 > size {
        return Err(invalid(
            "A sidecar or Markdown input exceeded its size limit.",
        ));
    }
    Ok(data)
}

fn hash_reader(
    reader: impl Read,
    size: u64,
    writer: &mut impl Write,
) -> Result<(String, u64), Error> {
    let mut hash = Sha256::new();
    let mut reader = crate::cancellation::reading(reader.take(size + 1));
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > size {
            return Err(invalid("A sidecar member exceeded the declared size."));
        }
        hash.update(&buffer[..count]);
        writer.write_all(&buffer[..count])?;
    }
    if total != size {
        return Err(invalid("A sidecar member did not match its declared size."));
    }
    Ok((hex_digest(&hash.finalize()), total))
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        result.push(char::from(HEX[usize::from(byte >> 4)]));
        result.push(char::from(HEX[usize::from(byte & 15)]));
    }
    result
}

fn is_digest(value: &Value) -> bool {
    value.as_str().is_some_and(|value| {
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn hash_matches(actual: &str, value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|expected| actual.eq_ignore_ascii_case(expected))
}

fn compare_hash(actual: &str, value: &Value, name: &str) -> Result<(), Error> {
    if !hash_matches(actual, value) {
        return Err(invalid(format!(
            "The sidecar checksum does not match: {name}."
        )));
    }
    Ok(())
}

fn read_json(bytes: &[u8]) -> Result<Value, Error> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|error| invalid(format!("Invalid sidecar JSON: {error}.")))
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, Error> {
    value[field]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid(format!("A sidecar field is missing or invalid: {field}.")))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidDocument(message.into().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    const LEGACY_MARKDOWN: &str = "v0.1.7-docx.md";
    const LEGACY_SIDECAR: &str = "v0.1.7-docx.drmd";

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, Vec<u8>) {
        let directory = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Legacy");
        // The checked-in fixture was renamed after export. Re-create its
        // original relative names without changing any of its bound bytes.
        let markdown = directory.path().join("legacy.md");
        let sidecar = directory.path().join("legacy.drmd");
        fs::copy(fixtures.join(LEGACY_MARKDOWN), &markdown).unwrap();
        copy_directory(&fixtures.join(LEGACY_SIDECAR), &sidecar);
        let original = fs::read(sidecar.join("source/original.docx")).unwrap();
        (directory, markdown, sidecar, original)
    }

    fn copy_directory(from: &Path, to: &Path) {
        fs::create_dir(to).unwrap();
        for child in fs::read_dir(from).unwrap() {
            let child = child.unwrap();
            let target = to.join(child.file_name());
            if child.file_type().unwrap().is_dir() {
                copy_directory(&child.path(), &target);
            } else {
                fs::copy(child.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn restores_checked_in_legacy_directory_byte_for_byte() {
        let (_directory, markdown, sidecar, original) = fixture();
        let manifest = fs::read(sidecar.join(MANIFEST)).unwrap();
        let restored = restore_original(&markdown, None, false).unwrap();
        assert_eq!(
            restored.output_path.file_name(),
            Some(OsStr::new("legacy-restored.docx"))
        );
        assert_eq!(restored.bytes_written, original.len() as u64);
        assert_eq!(fs::read(restored.output_path).unwrap(), original);
        assert_eq!(fs::read(sidecar.join(MANIFEST)).unwrap(), manifest);
        assert!(!sidecar.join("reports/restore-report.json").exists());
    }

    #[test]
    fn accepts_zip_sidecar_and_honors_overwrite() {
        let (directory, markdown, sidecar, original) = fixture();
        let old_sidecar = directory.path().join("legacy-directory");
        fs::rename(&sidecar, &old_sidecar).unwrap();
        let checksums = fs::read(old_sidecar.join(CHECKSUMS)).unwrap();
        let names = read_json(&checksums).unwrap();
        let mut archive = zip::ZipWriter::new(File::create(&sidecar).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for name in names
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .chain([CHECKSUMS])
        {
            archive.start_file(name, options).unwrap();
            io::copy(
                &mut File::open(old_sidecar.join(name)).unwrap(),
                &mut archive,
            )
            .unwrap();
        }
        archive.finish().unwrap();
        let zip_bytes = fs::read(&sidecar).unwrap();
        let output = directory.path().join("replacement.docx");
        fs::write(&output, "other bytes").unwrap();
        assert!(matches!(
            restore_original(&markdown, Some(&output), false),
            Err(Error::Exists(_))
        ));
        assert_eq!(fs::read(&output).unwrap(), b"other bytes");
        restore_original(&markdown, Some(&output), true).unwrap();
        assert_eq!(fs::read(&output).unwrap(), original);
        assert_eq!(fs::read(&sidecar).unwrap(), zip_bytes);
    }

    #[test]
    fn rejects_edited_markdown_before_making_output() {
        let (directory, markdown, _, _) = fixture();
        let mut editable = fs::OpenOptions::new().append(true).open(&markdown).unwrap();
        editable.write_all(b"Changed by the user.").unwrap();
        drop(editable);
        let output = directory.path().join("new/output.docx");
        assert!(matches!(
            restore_original(&markdown, Some(&output), true),
            Err(Error::Unsupported(_))
        ));
        assert!(!output.parent().unwrap().exists());
    }

    #[test]
    fn editable_restore_changes_only_the_proven_word_text_span() {
        let (_directory, markdown, sidecar, original) = fixture();
        let before_text = "v0.1.7 compatibility fixture";
        let after_text = "更新後の段落 😀";
        let source_markdown = fs::read_to_string(&markdown).unwrap();
        fs::write(&markdown, source_markdown.replace(before_text, after_text)).unwrap();
        let restored = restore_edited_docx(&markdown, None, false).unwrap();
        let output_bytes = fs::read(restored.output_path).unwrap();
        let mut before = zip::ZipArchive::new(io::Cursor::new(&original)).unwrap();
        let mut after = zip::ZipArchive::new(io::Cursor::new(&output_bytes)).unwrap();
        assert_eq!(before.len(), after.len());
        for index in 0..before.len() {
            let name = before.name_for_index(index).unwrap().unwrap().into_owned();
            assert_eq!(after.name_for_index(index).unwrap().unwrap(), name);
            if name == "word/document.xml" {
                let old = read_bounded(before.by_name(&name).unwrap(), 10_000).unwrap();
                let new = read_bounded(after.by_name(&name).unwrap(), 10_000).unwrap();
                assert_eq!(
                    String::from_utf8(new).unwrap(),
                    String::from_utf8(old)
                        .unwrap()
                        .replace(before_text, after_text)
                );
            } else {
                let old = read_bounded(before.by_index_raw(index).unwrap(), 10_000).unwrap();
                let new = read_bounded(after.by_index_raw(index).unwrap(), 10_000).unwrap();
                assert_eq!(old, new, "{name}");
            }
        }
        assert_eq!(restored.bytes_written, output_bytes.len() as u64);
        assert_eq!(
            fs::read(sidecar.join("source/original.docx")).unwrap(),
            original
        );
    }

    #[test]
    fn editable_restore_refuses_changes_outside_the_mapped_plain_paragraph() {
        let (directory, markdown, _, _) = fixture();
        let baseline = fs::read_to_string(&markdown).unwrap();
        let output = directory.path().join("new/output.docx");
        let edit = baseline.replace("v0.1.7 compatibility fixture", "Replacement");
        for rejected in [
            edit.replace(
                "preserve_drmd_comments: true",
                "preserve_drmd_comments: false",
            ),
            edit.replace("Replacement", "**bold text**"),
            edit.replace("Replacement", "one line\nanother line"),
            edit.replace("Replacement", ""),
            edit + "\nExtra paragraph",
        ] {
            fs::write(&markdown, rejected).unwrap();
            assert!(matches!(
                restore_edited_docx(&markdown, Some(&output), true),
                Err(Error::Unsupported(_))
            ));
            assert!(!output.parent().unwrap().exists());
        }
    }

    #[test]
    fn rejects_tampered_members_and_incomplete_inventory() {
        let (directory, markdown, sidecar, _) = fixture();
        let report_path = sidecar.join("reports/export-report.md");
        let old_report = fs::read(&report_path).unwrap();
        let output = directory.path().join("new/output.docx");
        fs::write(&report_path, b"replacement").unwrap();
        let error = restore_original(&markdown, Some(&output), false).unwrap_err();
        assert!(error.to_string().contains("reports/export-report.md"));
        fs::write(&report_path, old_report).unwrap();
        fs::write(sidecar.join("unexpected"), b"unlisted").unwrap();
        let error = restore_original(&markdown, Some(&output), false).unwrap_err();
        assert!(error.to_string().contains("inventory"));
        assert!(!output.parent().unwrap().exists());
    }

    #[test]
    fn protects_markdown_original_and_workspace_even_with_overwrite() {
        let (directory, markdown, sidecar, original) = fixture();
        let stored = sidecar.join("source/original.docx");
        let historical = directory.path().join("legacy.docx");
        let alias = directory.path().join("same-file.docx");
        fs::write(&historical, b"unmodified historical document").unwrap();
        fs::hard_link(&stored, &alias).unwrap();
        for output in [
            &markdown,
            &historical,
            &alias,
            &sidecar.join("reports/new.docx"),
        ] {
            assert!(matches!(
                restore_original(&markdown, Some(output), true),
                Err(Error::InvalidInput(_))
            ));
        }
        assert_eq!(
            fs::read(historical).unwrap(),
            b"unmodified historical document"
        );
        assert_eq!(fs::read(stored).unwrap(), original);
    }

    #[test]
    fn racing_without_overwrite_has_one_winner() {
        let (directory, markdown, _, original) = fixture();
        let output = directory.path().join("same-target.docx");
        let barrier = Barrier::new(2);
        let [first, second] = std::thread::scope(|scope| {
            let restore = || {
                barrier.wait();
                restore_original(&markdown, Some(&output), false)
            };
            let first = scope.spawn(restore);
            let second = scope.spawn(restore);
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
        assert!(matches!(first, Err(Error::Exists(_))) || matches!(second, Err(Error::Exists(_))));
        assert_eq!(fs::read(&output).unwrap(), original);
    }

    #[test]
    fn rejects_unsafe_zip_and_front_matter_paths_before_writing() {
        let (directory, markdown, sidecar, _) = fixture();
        fs::rename(&sidecar, directory.path().join("original-files")).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&sidecar).unwrap());
        zip.start_file("../outside.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"outside").unwrap();
        zip.finish().unwrap();
        assert!(matches!(
            restore_original(&markdown, None, false),
            Err(Error::InvalidDocument(_))
        ));
        fs::write(&markdown, b"---\nroundtrip_store: ../outside.drmd\n---\n").unwrap();
        assert!(matches!(
            restore_original(&markdown, None, false),
            Err(Error::InvalidDocument(_))
        ));
        assert!(!directory.path().join("legacy-restored.docx").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_members_and_sidecar_roots() {
        use std::os::unix::fs::symlink;

        let (directory, markdown, sidecar, _) = fixture();
        let member = sidecar.join("reports/export-report.md");
        let new_member = directory.path().join("report.md");
        fs::rename(&member, &new_member).unwrap();
        symlink(new_member, member).unwrap();
        assert!(matches!(
            restore_original(&markdown, None, false),
            Err(Error::InvalidDocument(_))
        ));
        let other_sidecar = directory.path().join("elsewhere");
        fs::rename(&sidecar, &other_sidecar).unwrap();
        symlink(other_sidecar, sidecar).unwrap();
        assert!(matches!(
            restore_original(&markdown, None, false),
            Err(Error::InvalidDocument(_))
        ));
    }
}
