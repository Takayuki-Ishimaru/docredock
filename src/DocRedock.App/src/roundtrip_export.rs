//! Native export of a Markdown baseline and its verified restoration workspace.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::{
    markdown_path, open_office, read_document_bytes, read_input,
    restore::{checked_file_name, digest},
    Document, Error, Format, MAX_FILE_BYTES, VERSION,
};

mod projection;
mod sheets;
mod slides;
mod source_index;
pub(crate) mod transaction;

const MAX_METADATA_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    RoundTrip,
    Audit,
}

impl Profile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RoundTrip => "roundtrip",
            Self::Audit => "audit",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SidecarForm {
    Directory,
    Zip,
}

#[derive(Debug)]
pub struct RoundtripExported {
    pub format: Format,
    pub output_path: PathBuf,
    pub sidecar_path: PathBuf,
    pub bytes_written: u64,
    pub editable: bool,
    pub warnings: Vec<String>,
}

pub fn export_roundtrip(
    source: &Path,
    directory: &Path,
    allow_pdf: bool,
    overwrite: bool,
    profile: Profile,
    form: SidecarForm,
) -> Result<RoundtripExported, Error> {
    export_roundtrip_to(
        source,
        &markdown_path(source, directory)?,
        allow_pdf,
        overwrite,
        profile,
        form,
    )
}

/// Saves a standalone Markdown baseline together with its sibling `.drmd`.
pub fn export_roundtrip_to(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    profile: Profile,
    form: SidecarForm,
) -> Result<RoundtripExported, Error> {
    export_baseline(source, output_path, allow_pdf, overwrite, profile, form, None)
}

pub(crate) fn export_baseline(
    source: &Path,
    output_path: &Path,
    allow_pdf: bool,
    overwrite: bool,
    profile: Profile,
    form: SidecarForm,
    document_id: Option<&str>,
) -> Result<RoundtripExported, Error> {
    let source_name = portable_name(source)?;
    let projection_name = portable_name(output_path)?;
    if !output_path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err(Error::InvalidInput(
            "Round-trip output requires an .md extension.",
        ));
    }
    let (extension, format) = source_format(source)?;
    if format == Format::Pdf && !allow_pdf {
        return Err(Error::Unsupported("PDF input requires --allow-pdf."));
    }
    let sidecar_path = output_path.with_extension("drmd");
    let sidecar_name = portable_name(&sidecar_path)?;
    let source_path = source.canonicalize()?;
    let historical_path = source_path.to_str().ok_or(Error::InvalidInput(
        "Round-trip sources need a UTF-8 absolute path.",
    ))?;
    let original = read_input(&source_path, MAX_FILE_BYTES)?;
    let mut warnings = Vec::new();
    let index = if format != Format::Pdf {
        let (archive, detected) = open_office(&original)?;
        if detected != format {
            return Err(Error::InvalidInput(
                "The source extension does not match its Office package.",
            ));
        }
        Some(source_index::make(archive, &extension, &mut warnings)?)
    } else {
        if !original.starts_with(b"%PDF-") {
            return Err(Error::InvalidInput(
                "The source extension does not match a PDF.",
            ));
        }
        None
    };
    let source_hash = digest(&original);
    let generated_id = format!("doc_{}", &source_hash[..16]);
    let document_id = document_id.unwrap_or(&generated_id);
    if document_id.is_empty()
        || document_id.len() > 128
        || !document_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(Error::InvalidInput("The rebase document identifier is invalid."));
    }
    let projection_seed = format!("{source_hash}\0{projection_name}\0{}", profile.as_str());
    let projection_id = format!("proj_{}", &digest(projection_seed.as_bytes())[..16]);
    let document = match read_document_bytes(&original, allow_pdf) {
        Ok(document) => document,
        Err(Error::Unsupported(reason)) => {
            warnings.push(format!("Native content extraction: {reason}"));
            Document {
                format,
                sections: Vec::new(),
            }
        }
        Err(error) => return Err(error),
    };
    let projected = projection::make(
        &document,
        index.as_ref(),
        document_id,
        &projection_id,
        sidecar_name,
    )?;
    if projected.is_empty {
        warnings.push("The native Markdown projection contains no extractable text.".into());
    }
    let editable = projected.editable;
    let indexed_slices = projected.slices.is_some();
    let mut members = BTreeMap::new();
    members.insert("graph/index.json", json_bytes(&projected.graph)?);
    members.insert("maps/projection-map.jsonl", projected.map);
    members.insert("maps/anchor-map.jsonl", projected.anchors);
    members.insert(
        "assets/index.json",
        json_bytes(&json!({"schema_version":"1.0","assets":[]}))?,
    );
    if let Some(slices) = projected.slices {
        members.insert("source/indexes/xml-slices.jsonl", slices);
    }
    let provider_id = match format {
        Format::Docx => "docredock.rust.docx",
        Format::Xlsx => "docredock.rust.xlsx",
        Format::Pptx => "docredock.rust.pptx",
        Format::Pdf => "docredock.rust.pdf",
    };
    let provider = |id| {
        json!({"id": id, "version": VERSION, "interface_version": 1,
        "engine_version": null, "sha256": "built-in"})
    };
    let providers = json!({
        "format_adapter": provider(provider_id),
        "markdown": provider("docredock.rust.markdown"),
        "ocr": provider("docredock.ocr.none"),
    });
    let (macro_enabled, encrypted, signed) = if let Some(index) = index {
        members.insert(
            "source/indexes/package-index.json",
            json_bytes(&index.entries)?,
        );
        members.insert(
            "source/indexes/relationship-graph.json",
            json_bytes(&index.relationships)?,
        );
        (index.macro_enabled, index.encrypted, index.signed)
    } else {
        (
            false,
            warnings.iter().any(|warning| warning.contains("encrypted")),
            false,
        )
    };
    members.insert("reports/provider-report.json", json_bytes(&providers)?);
    members.insert(
        "reports/export-report.json",
        json_bytes(&json!({
            "schema_version": "1.0", "operation": "export", "success": true,
            "fidelity_level": "F0", "package_preservation_level": "byte-identical",
            "summary": "Native round-trip workspace baseline created",
            "warnings": warnings, "diagnostics": [],
        }))?,
    );
    let mut report =
        String::from("# Round-trip export\n\nThe source is preserved byte-for-byte.\n");
    for warning in &warnings {
        report.push_str("\n- ");
        report.push_str(warning);
    }
    if editable {
        report.push_str("\n\nThe marked text blocks support verified editing.\n");
    }
    members.insert("reports/export-report.md", report.into_bytes());

    let mut hashes: BTreeMap<_, _> = members
        .iter()
        .map(|(&path, bytes)| (path.to_owned(), digest(bytes)))
        .collect();
    let mut integrity = json!({
        "baseline_graph_sha256": hashes["graph/index.json"],
        "projection_map_sha256": hashes["maps/projection-map.jsonl"],
        "asset_index_sha256": hashes["assets/index.json"],
        "markdown_baseline_sha256": digest(projected.markdown.as_bytes()),
    });
    if indexed_slices {
        integrity["raw_slice_index_sha256"] = json!(hashes["source/indexes/xml-slices.jsonl"]);
    }
    let manifest = json_bytes(&json!({
        "schema_version": crate::restore::SIDECAR_SCHEMA_VERSION, "document_id": document_id,
        "generator": {"name": "docredock-rust", "version": VERSION},
        "source": {
            "file_name": source_name, "format": format.as_str(), "sha256": source_hash,
            "original_path": historical_path, "size": original.len(),
            "source_revision_id": format!("rev_{}", &source_hash[..16]),
            "macro_enabled": macro_enabled, "encrypted": encrypted, "signed": signed,
        },
        "providers": providers,
        "projection": {
            "file_name": projection_name, "profile": profile.as_str(), "projection_id": projection_id,
            "content_policy": "visible", "encoding": "utf-8", "line_endings": "lf",
            "partitioned": true, "contributor_map_schema": "1.0",
        },
        "ocr": {"enabled": false, "languages": [], "derived_schema": "1.1", "status_summary": {}},
        "preservation": {"f0_byte_restore": true, "original_slice_indexed": indexed_slices,
            "raw_zip_entry_copy_supported": false},
        "capabilities": {"byte_restore": true, "editable_restore": editable,
            "render": false, "graph_chunks": false},
        "integrity": integrity,
    }))?;
    hashes.insert("manifest.json".into(), digest(&manifest));
    hashes.insert(format!("source/original.{extension}"), source_hash);
    members.insert("manifest.json", manifest);
    members.insert(
        "checksums.json",
        serde_json::to_vec(&hashes).map_err(invalid)?,
    );
    let source_member = format!("source/original.{extension}");
    let parts = members
        .iter()
        .map(|(&path, bytes)| (path, bytes.as_slice()))
        .chain(std::iter::once((
            source_member.as_str(),
            original.as_slice(),
        )));
    transaction::publish(
        &source_path,
        output_path,
        &sidecar_path,
        projected.markdown.as_bytes(),
        parts,
        form,
        overwrite,
    )?;
    Ok(RoundtripExported {
        format,
        output_path: output_path.to_owned(),
        sidecar_path,
        bytes_written: projected.markdown.len() as u64,
        editable,
        warnings,
    })
}

fn portable_name(path: &Path) -> Result<&str, Error> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or(Error::InvalidInput(
            "Round-trip files need a UTF-8 file name.",
        ))?;
    checked_file_name(name)?;
    Ok(name)
}

fn source_format(path: &Path) -> Result<(String, Format), Error> {
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .ok_or(Error::Unsupported(
            "Round-trip export requires a supported file extension.",
        ))?
        .to_ascii_lowercase();
    let format = match extension.as_str() {
        "docx" | "docm" => Format::Docx,
        "xlsx" | "xlsm" => Format::Xlsx,
        "pptx" | "pptm" => Format::Pptx,
        "pdf" => Format::Pdf,
        _ => {
            return Err(Error::Unsupported(
                "Round-trip export requires DOCX, XLSX, PPTX or PDF.",
            ))
        }
    };
    Ok((extension, format))
}

fn json_bytes(value: &Value) -> Result<Vec<u8>, Error> {
    let mut bytes = serde_json::to_vec(value).map_err(invalid)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_METADATA_BYTES {
        return Err(Error::Unsupported("Round-trip metadata exceeds 64 MiB."));
    }
    Ok(bytes)
}

fn append_json_line(output: &mut Vec<u8>, value: &Value) -> Result<(), Error> {
    serde_json::to_writer(&mut *output, value).map_err(invalid)?;
    output.push(b'\n');
    if output.len() > MAX_METADATA_BYTES {
        return Err(Error::Unsupported("Round-trip metadata exceeds 64 MiB."));
    }
    Ok(())
}

fn invalid(error: impl Into<crate::model::BoxError>) -> Error {
    Error::InvalidDocument(error.into())
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
