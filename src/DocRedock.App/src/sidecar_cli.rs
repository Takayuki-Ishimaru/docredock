use docredock_rust::{restore, source, Error};
use serde_json::json;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Verify,
    Migrate,
    Inspect,
    Pack,
    Unpack,
}

pub(crate) fn run(
    operation: Operation,
    args: &[OsString],
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let mut input = None;
    let mut destination = None;
    let mut schema = None;
    let mut as_json = false;
    let mut sidecar_only = false;
    let mut overwrite = false;
    let mut in_place = false;
    let mut positional = false;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        if !positional {
            match argument.to_str() {
                Some("--") => {
                    positional = true;
                    continue;
                }
                Some("--json") => {
                    as_json = true;
                    continue;
                }
                Some("--to-schema") if operation == Operation::Migrate => {
                    let Some(value) = args
                        .next()
                        .and_then(|value| value.to_str())
                        .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    else {
                        writeln!(err, "--to-schema requires a schema version.")?;
                        return Ok(2);
                    };
                    if schema.replace(value).is_some() {
                        writeln!(err, "Specify --to-schema only once.")?;
                        return Ok(2);
                    }
                    continue;
                }
                Some(option)
                    if operation == Operation::Migrate && option.starts_with("--to-schema=") =>
                {
                    let value = &option["--to-schema=".len()..];
                    if value.is_empty() || schema.replace(value).is_some() {
                        writeln!(err, "Specify one target schema version.")?;
                        return Ok(2);
                    }
                    continue;
                }
                Some("--sidecar") if operation == Operation::Pack => {
                    sidecar_only = true;
                    continue;
                }
                Some("--force") if operation == Operation::Pack => {
                    overwrite = true;
                    continue;
                }
                Some("--force") if operation == Operation::Unpack => {
                    writeln!(err, "Unpack cannot overwrite an existing destination. Specify a new destination with --output.")?;
                    return Ok(2);
                }
                Some("-o" | "--output")
                    if matches!(operation, Operation::Pack | Operation::Unpack) =>
                {
                    let Some(value) = args
                        .next()
                        .filter(|value| !value.is_empty() && !super::is_option(value))
                    else {
                        writeln!(err, "--output requires a path.")?;
                        return Ok(2);
                    };
                    if destination.replace(Path::new(value)).is_some() {
                        writeln!(err, "Specify --output only once.")?;
                        return Ok(2);
                    }
                    continue;
                }
                Some("--in-place") if matches!(operation, Operation::Pack | Operation::Unpack) => {
                    in_place = true;
                    continue;
                }
                _ if super::is_option(argument) => {
                    writeln!(err, "Unknown option: {}", argument.to_string_lossy())?;
                    return Ok(2);
                }
                _ => {}
            }
        }
        if input.replace(Path::new(argument)).is_some() {
            writeln!(err, "Specify exactly one input path.")?;
            return Ok(2);
        }
    }
    let Some(input) = input.filter(|path| !path.as_os_str().is_empty() && *path != Path::new("-"))
    else {
        writeln!(err, "An input file or sidecar path is required.")?;
        return Ok(2);
    };
    if destination == Some(Path::new("-")) {
        writeln!(err, "--output must be a file or directory path.")?;
        return Ok(2);
    }
    if in_place && destination.is_some() {
        writeln!(err, "--in-place cannot be combined with --output.")?;
        return Ok(2);
    }
    if in_place && operation == Operation::Pack && !sidecar_only {
        writeln!(err, "--in-place requires pack --sidecar.")?;
        return Ok(2);
    }
    if operation == Operation::Migrate {
        let Some(schema) = schema else {
            writeln!(err, "migrate requires --to-schema.")?;
            return Ok(2);
        };
        if schema != restore::SIDECAR_SCHEMA_VERSION {
            return failure(
                Error::Unsupported("The requested migration target is not supported."),
                as_json,
                out,
                err,
            );
        }
        if !input.is_file()
            || !input
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("md"))
        {
            writeln!(err, "migrate requires a Markdown projection.")?;
            return Ok(2);
        }
        match restore::verify(input) {
            Ok(_) if as_json => writeln!(
                out,
                "{}",
                json!({
                    "schema_version": schema, "migrated": false,
                })
            )?,
            Ok(_) => writeln!(
                out,
                "Workspace already uses schema {schema}; no migration was required."
            )?,
            Err(error) => return failure(error, as_json, out, err),
        }
        return Ok(0);
    }
    let verified = match operation {
        Operation::Verify => restore::verify(input),
        Operation::Migrate => unreachable!("migration handled above"),
        Operation::Inspect if is_roundtrip(input) => restore::verify(input),
        Operation::Inspect => return inspect_source(input, as_json, out, err),
        Operation::Pack => {
            let result = if in_place {
                restore::pack_sidecar_in_place(input)
            } else {
                restore::pack(input, destination, sidecar_only, overwrite)
            };
            return transport(result, "Packed", as_json, out, err);
        }
        Operation::Unpack => {
            let result = if in_place {
                restore::unpack_sidecar_in_place(input)
            } else {
                restore::unpack(input, destination)
            };
            return transport(result, "Unpacked", as_json, out, err);
        }
    };
    let result = match verified {
        Ok(result) => result,
        Err(error) => return failure(error, as_json, out, err),
    };
    if as_json {
        writeln!(
            out,
            "{}",
            json!({
                "valid": true,
                "document_id": result.document_id,
                "format": result.format,
                "macro_enabled": result.macro_enabled,
                "projection_changed": result.projection_changed,
                "byte_restore": result.byte_restore,
                "editable_restore": result.editable_restore,
                "ocr": {
                    "completed": result.ocr_completed,
                    "unavailable": result.ocr_unavailable,
                    "failed": result.ocr_failed,
                },
                "member_count": result.member_count,
            })
        )?;
    } else if operation == Operation::Inspect {
        writeln!(out, "Document ID: {}", result.document_id)?;
        writeln!(out, "Format: {}", result.format)?;
        writeln!(out, "Macro enabled: {}", result.macro_enabled)?;
        writeln!(out, "Projection changed: {}", result.projection_changed)?;
        writeln!(out, "Byte restore: {}", result.byte_restore)?;
        writeln!(out, "Editable restore: {}", result.editable_restore)?;
        writeln!(
            out,
            "OCR completed/unavailable/failed: {}/{}/{}",
            result.ocr_completed, result.ocr_unavailable, result.ocr_failed,
        )?;
    } else {
        if result.projection_changed {
            writeln!(
                out,
                "WARNING markdown.hash: The Markdown projection differs from its baseline hash."
            )?;
        }
        writeln!(out, "Verified: {}", input.display())?;
        writeln!(out, "Projection changed: {}", result.projection_changed)?;
    }
    Ok(u8::from(
        operation == Operation::Verify && result.projection_changed,
    ))
}

fn is_roundtrip(input: &Path) -> bool {
    input.is_dir()
        || input.extension().is_some_and(|extension| {
            ["md", "drmd", "drmdpkg"]
                .iter()
                .any(|value| extension.eq_ignore_ascii_case(value))
        })
}

fn inspect_source(
    input: &Path,
    as_json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    match source::read(input, source::Selector::Inventory, true, 0, 1) {
        Ok(result) => {
            if as_json {
                writeln!(out, "{}", result.data)?;
            } else {
                let format = result.data["format"].as_str().unwrap_or("unknown");
                writeln!(out, "Format: {format}")?;
                if let Some(pages) = result.data["page_count"].as_u64() {
                    writeln!(out, "Pages: {pages}")?;
                }
                if let Some(sheets) = result.data["sheets"].as_array() {
                    writeln!(out, "Worksheets: {}", sheets.len())?;
                }
                if let Some(slides) = result.data["slide_count"].as_u64() {
                    writeln!(out, "Slides: {slides}")?;
                }
            }
            Ok(0)
        }
        Err(error) => failure(error, as_json, out, err),
    }
}

fn transport(
    result: Result<restore::Transported, Error>,
    action: &str,
    as_json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    match result {
        Ok(result) => {
            if as_json {
                writeln!(
                    out,
                    "{}",
                    json!({
                        "output_path": result.output_path.to_string_lossy(),
                        "markdown_path": result.markdown_path.as_deref().map(Path::to_string_lossy),
                        "sidecar_path": result.sidecar_path.as_deref().map(Path::to_string_lossy),
                        "entry_count": result.entry_count,
                    })
                )?;
            } else {
                writeln!(
                    out,
                    "{action}: {} ({} entries)",
                    result.output_path.display(),
                    result.entry_count
                )?;
            }
            Ok(0)
        }
        Err(error) => failure(error, as_json, out, err),
    }
}

fn failure(
    error: Error,
    as_json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    if as_json {
        writeln!(
            out,
            "{}",
            json!({"valid": false, "error": error.to_string()})
        )?;
    } else {
        writeln!(err, "{error}")?;
    }
    Ok(error.exit_code())
}
