use crate::{
    ai_package, ai_package_read, html, output_path, source,
    tools::{
        export_projection_summary, export_properties, failure, mcp_export_summary, success,
        Arguments, ExportOptions, OcrMode, ToolFailure,
    },
    Error,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, value::RawValue, Value};
use std::path::Path;

const TOOLS: &[&str] = &[
    "export_html",
    "export_ai_package",
    "package_review",
    "package_search",
    "package_read",
    "read_source",
];

pub(crate) fn known(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(crate) fn definitions() -> Vec<Value> {
    let string = || json!({"type": "string"});
    let flag = || json!({"type": "boolean"});
    let natural = |minimum: usize| json!({"type": "integer", "minimum": minimum});
    let mut html = export_properties();
    html["office_layout"] = json!({"type": "string", "enum": ["auto", "source", "structured"]});
    let mut package = export_properties();
    package["package_format"] = json!({"type": "string", "enum": ["dir", "zip"], "default": "dir",
        "description": "An atomically published new folder or a single ZIP file. Existing folders are never replaced."});
    package["chunk_chars"] = json!({"type": "integer", "minimum": 128, "maximum": 1000000});
    package["table_row_blocks"] = json!({"type": "boolean", "default": false,
        "description": "Repeat the table header in bounded worksheet row blocks."});
    vec![
        definition(
            "export_html",
            "Export a standalone HTML file. Source layout uses supported native geometry from Word, Excel and PowerPoint.",
            &["path"],
            html,
        ),
        definition(
            "export_ai_package",
            "Export a verified AI package with Markdown parts and a source index.",
            &["path"],
            package,
        ),
        definition(
            "package_review",
            "Verify a package and return its review instructions.",
            &["package"],
            json!({"package": string()}),
        ),
        definition(
            "package_search",
            "Search verified package parts. Review-required packages withhold text without allow_review.",
            &["package", "query"],
            json!({"package": string(), "query": string(), "allow_review": flag()}),
        ),
        definition(
            "package_read",
            "Read a verified Markdown part and optionally its source metadata.",
            &["package", "part"],
            json!({"package": string(), "part": string(), "allow_review": flag(),
                "with_sources": flag(), "source_detail": {"type": "string", "enum": ["full", "compact"]},
                "offset": natural(0), "max_chars": {"type": "integer", "minimum": 1, "maximum": 200000}}),
        ),
        definition(
            "read_source",
            "List the source inventory or explicitly read one part, image, sheet, slide, PDF page or projection node. Raw data can include hidden text or revisions.",
            &["path"],
            json!({"path": string(), "part": string(), "image": string(), "sheet": string(), "range": string(),
                "slide": natural(1), "page": natural(1), "node": string(), "allow_pdf": flag(),
                "ocr": flag(), "ocr_language": string(), "offset": natural(0),
                "max_chars": {"type": "integer", "minimum": 1, "maximum": 200000, "default": 20000}}),
        ),
    ]
}

fn definition(name: &str, description: &str, required: &[&str], properties: Value) -> Value {
    json!({
        "name": name, "description": description, "inputSchema": {
            "type": "object", "required": required, "additionalProperties": false, "properties": properties
        }
    })
}

pub(crate) fn call(name: &str, raw: Option<&RawValue>) -> Value {
    match dispatch(name, raw) {
        Ok((mut data, image)) => {
            if data["status"] == "review-required" {
                data["status"] = json!("review_required");
                data["exit_code"] = json!(11);
            }
            let extra = data["package_path"]
                .as_str()
                .map(|path| format!("package_path: {path}"))
                .into_iter()
                .collect::<Vec<_>>();
            let mut reply = success(data, &extra);
            if let Some(image) = image.filter(|_| reply["isError"] == false) {
                if let Some(content) = reply["content"].as_array_mut() {
                    content.push(json!({"type": "image", "mimeType": image.mime_type,
                        "data": STANDARD.encode(image.bytes)
                    }));
                }
            }
            reply
        }
        Err(error) => failure(error),
    }
}

fn dispatch(
    name: &str,
    raw: Option<&RawValue>,
) -> Result<(Value, Option<source::Image>), ToolFailure> {
    let mut fields = Arguments::new(raw)?;
    let data = match name {
        "export_html" | "export_ai_package" => {
            let options = ExportOptions::parse(&mut fields)?;
            let path = &options.source;
            let layout = if name == "export_html" {
                let value = fields.text("office_layout")?;
                let layout = value
                    .as_deref()
                    .map(|value| html::Layout::parse(value).ok_or("Invalid office_layout."))
                    .transpose()?
                    .unwrap_or_default();
                if layout == html::Layout::Source
                    && (options.read_options.content_policy != crate::ContentPolicy::Visible
                        || options.ocr == OcrMode::On)
                {
                    return Err(Error::Unsupported("Source HTML layout requires visible content and excludes an explicit OCR request.").into());
                }
                if options.read_options.content_policy != crate::ContentPolicy::Visible {
                    html::Layout::Structured
                } else {
                    layout
                }
            } else {
                html::Layout::Auto
            };
            let (chars, table_row_blocks, folder) = if name == "export_ai_package" {
                let folder = match fields.text("package_format")?.as_deref() {
                    None | Some("dir") => true,
                    Some("zip") => false,
                    _ => return Err("Invalid package_format.".into()),
                };
                (
                    fields.bounded_number("chunk_chars", 12_000, 128, 1_000_000)?,
                    fields.flag("table_row_blocks")?,
                    folder,
                )
            } else {
                (0, false, false)
            };
            fields.finish()?;
            let directory = options.destination()?;
            let (kind, export, ocr_used, diagnostics, revisions) = if name == "export_html" {
                let output = output_path(path, &directory.path, ".html")?;
                let export = if options.ocr == OcrMode::On {
                    (
                        html::export_document_html_to(
                            path,
                            &output,
                            options.overwrite,
                            &options.ocr_pdf()?,
                        )?,
                        true,
                        Vec::new(),
                        crate::word_revisions::RevisionReport::default(),
                    )
                } else {
                    let result = html::export_html_to_with_options(
                        path,
                        &output,
                        options.allow_pdf,
                        options.overwrite,
                        layout,
                        &options.sheets,
                        options.read_options,
                    );
                    match result {
                        Err(Error::Unsupported("The document has no extractable text."))
                            if options.ocr == OcrMode::Auto
                                && options.allow_pdf
                                && options.is_pdf() =>
                        {
                            (
                                html::export_document_html_to(
                                    path,
                                    &output,
                                    options.overwrite,
                                    &options.ocr_pdf()?,
                                )?,
                                true,
                                Vec::new(),
                                crate::word_revisions::RevisionReport::default(),
                            )
                        }
                        other => {
                            let (export, diagnostics, revisions) = other?;
                            (export, false, diagnostics, revisions)
                        }
                    }
                };
                ("html", export.0, export.1, export.2, export.3)
            } else {
                let suffix = if folder { "-package" } else { ".ai.zip" };
                let output = output_path(path, &directory.path, suffix)?;
                let package = ai_package::export_with_read_options(
                    path,
                    &output,
                    options.allow_pdf,
                    options.overwrite,
                    ai_package::ProjectionOptions {
                        sheets: &options.sheets,
                        target_chars: chars,
                        table_row_blocks,
                        token_estimate_multiplier: 1.0,
                        sanitized: options.read_options.content_policy
                            == crate::ContentPolicy::Sanitized,
                        ocr: options.package_ocr(),
                        folder,
                    },
                    options.read_options,
                )?;
                (
                    "ai-package",
                    package.export,
                    package.ocr_used,
                    package.diagnostics,
                    package.revisions,
                )
            };
            directory.keep();
            let summary =
                export_projection_summary(&export, options.read_options, diagnostics, revisions);
            mcp_export_summary(path, kind, &export, ocr_used, summary)
        }
        "package_review" => {
            let path = fields.require("package")?;
            fields.finish()?;
            ai_package_read::review(Path::new(&path)).map_err(ToolFailure::package)?
        }
        "package_search" => {
            let path = fields.require("package")?;
            let query = fields.require("query")?;
            let allow = fields.flag("allow_review")?;
            fields.finish()?;
            ai_package_read::search(Path::new(&path), &query, allow)
                .map_err(ToolFailure::package)?
        }
        "package_read" => {
            let path = fields.require("package")?;
            let part = fields.require("part")?;
            let allow = fields.flag("allow_review")?;
            let with_sources = fields.flag("with_sources")?;
            let detail = fields.text("source_detail")?;
            let offset = fields.number("offset")?.unwrap_or(0);
            let max = fields.bounded_number("max_chars", 200_000, 1, 200_000)?;
            let detail = match detail.as_deref() {
                Some(value @ ("full" | "compact")) => Some(value),
                Some(_) => return Err("Invalid source_detail.".into()),
                None if with_sources => Some("full"),
                None => None,
            };
            fields.finish()?;
            let mut result = ai_package_read::read(Path::new(&path), &part, allow, detail)
                .map_err(ToolFailure::package)?;
            if let Some(markdown) = result["markdown"].as_str() {
                let (window, next) = source::window(markdown, offset, max)?;
                result["markdown"] = json!(window);
                result["offset"] = json!(offset);
                result["next_offset"] = json!(next);
            }
            result
        }
        "read_source" => {
            let path = fields.require("path")?;
            let part = fields.text("part")?;
            let image = fields.text("image")?;
            let node = fields.text("node")?;
            let sheet = fields.text("sheet")?;
            let range = fields.text("range")?;
            let slide = fields.number("slide")?;
            let page = fields.number("page")?;
            let offset = fields.number("offset")?.unwrap_or(0);
            let max = fields.bounded_number("max_chars", 20_000, 1, 200_000)?;
            let allow_pdf = fields.flag("allow_pdf")?;
            let ocr = fields.flag("ocr")?;
            let language = fields.text("ocr_language")?;
            fields.finish()?;
            if slide == Some(0) || page == Some(0) {
                return Err("Slide and page selectors are 1-based.".into());
            }
            if range.is_some() && sheet.is_none() {
                return Err("range requires sheet.".into());
            }
            if (ocr || language.is_some()) && image.is_none() {
                return Err("OCR requires an image selector.".into());
            }
            let choices = [
                part.as_deref().map(source::Selector::Part),
                image.as_deref().map(|name| {
                    source::Selector::Image(
                        name,
                        (ocr || language.is_some()).then_some(language.as_deref().unwrap_or("eng")),
                    )
                }),
                node.as_deref().map(source::Selector::Node),
                sheet
                    .as_deref()
                    .map(|name| source::Selector::Sheet(name, range.as_deref())),
                slide.map(source::Selector::Slide),
                page.map(source::Selector::Page),
            ];
            let mut specified = choices.into_iter().flatten();
            let selector = specified.next().unwrap_or(source::Selector::Inventory);
            if specified.next().is_some() {
                return Err("Specify at most one source selector.".into());
            }
            let input = std::path::absolute(path).map_err(Error::from)?;
            let mut result = source::read(&input, selector, allow_pdf, offset, max)?;
            result.data["input"] = json!(input.to_string_lossy());
            return Ok((result.data, result.image));
        }
        _ => return Err(format!("Unknown tool: {name}").into()),
    };
    Ok((data, None))
}
