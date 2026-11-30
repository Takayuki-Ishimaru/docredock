use crate::{
    additional_tools, export_document_markdown,
    mcp::{Handler, RpcError},
    ocr, parse_sheet_names, read_document_with_office_ocr,
    visual_inference::VisualInferenceMode,
    word_revisions::{RevisionMode, RevisionReport},
    ContentPolicy, DocumentProjection, Error, Exported, ReadOptions,
};
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::BTreeMap,
    fmt,
    io::Read,
    path::{Path, PathBuf},
};

pub struct DocumentTools;

impl Handler for DocumentTools {
    fn tools(&self) -> Value {
        let mut properties = export_properties();
        properties["max_chars"] = json!({
            "type": "integer", "minimum": 1, "maximum": 200000,
            "description": "Maximum UTF-16 length of the Markdown preview.", "default": 40000,
        });
        let mut tools = vec![json!({
            "name": "export_markdown",
            "description": "Extract text and tables from DOCX, XLSX, PPTX or a text PDF and write readable Markdown.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "additionalProperties": false,
                "properties": properties
            }
        })];
        tools.extend(additional_tools::definitions());
        Value::Array(tools)
    }

    fn call(&mut self, name: &str, arguments: Option<&RawValue>) -> Result<Value, RpcError> {
        if name != "export_markdown" {
            if additional_tools::known(name) {
                return Ok(additional_tools::call(name, arguments));
            }
            return Err(RpcError {
                code: -32602,
                message: format!("Unknown tool: {name}"),
            });
        }
        let result = export_tool(arguments);
        Ok(match result {
            Ok((summary, limit, markdown)) => {
                let preview = truncate_preview(&markdown, limit);
                let mut reply = success(summary.clone(), &[preview.0]);
                reply["structuredContent"]["export"] = summary;
                reply["structuredContent"]["preview_truncated"] = json!(preview.1);
                reply
            }
            Err(error) => failure(error),
        })
    }
}

fn export_tool(arguments: Option<&RawValue>) -> Result<(Value, usize, String), ToolFailure> {
    let mut fields = Arguments::new(arguments)?;
    let options = ExportOptions::parse(&mut fields)?;
    let limit = fields.bounded_number("max_chars", 40_000, 1, 200_000)?;
    fields.finish()?;
    let (projection, ocr_used) = if options.ocr == OcrMode::On {
        (DocumentProjection::from_document(options.ocr_pdf()?), true)
    } else {
        let (projection, ocr_used) = read_document_with_office_ocr(
            &options.source,
            options.allow_pdf,
            &options.sheets,
            options.read_options,
            (options.ocr == OcrMode::Auto).then_some(options.language.as_str()),
        )?;
        if options.ocr == OcrMode::Auto
            && projection.hidden_items == 0
            && ocr::needs_pdf_ocr(&projection.document)
        {
            (DocumentProjection::from_document(options.ocr_pdf()?), true)
        } else {
            (projection, ocr_used)
        }
    };
    let directory = options.destination()?;
    let (export, markdown) = export_document_markdown(
        &options.source,
        &directory.path,
        options.overwrite,
        &projection.document,
    )?;
    directory.keep();
    let summary = export_projection_summary(
        &export,
        options.read_options,
        projection.diagnostics(options.read_options.revisions),
        projection.revisions,
    );
    let summary = mcp_export_summary(&options.source, "markdown", &export, ocr_used, summary);
    Ok((summary, limit, markdown))
}

pub(crate) fn export_properties() -> Value {
    json!({
        "path": { "type": "string", "description": "Input document path." },
        "output_dir": { "type": "string", "description": "Destination directory. Defaults to a new temporary directory." },
        "allow_pdf": { "type": "boolean", "default": false },
        "overwrite": { "type": "boolean", "default": false },
        "content_policy": { "type": "string", "enum": ["visible", "complete", "sanitized"], "default": "visible" },
        "revisions": { "type": "string", "enum": ["final", "markup", "reject"], "description": "Word revision policy. Defaults to markup for visible/complete and final for sanitized." },
        "allow_revision_sharing": { "type": "boolean", "default": false },
        "visual_inference": { "type": "string", "enum": ["native-only", "safe", "balanced"], "default": "safe" },
        "no_diagrams": { "type": "boolean", "default": false },
        "sheets": { "type": "string", "description": "Comma-separated visible worksheet names for XLSX." },
        "lang": { "type": "string", "enum": ["ja", "en"], "description": "Default language for PDF OCR." },
        "ocr": { "type": "string", "enum": ["off", "on", "auto"], "default": "off",
            "description": "PDF OCR. Auto tries OCR when a PDF has no extractable text." },
        "ocr_language": { "type": "string", "description": "Explicit OCR language code, such as eng or jpn+eng." }
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum OcrMode {
    Off,
    On,
    Auto,
}

pub(crate) struct ExportOptions {
    pub source: PathBuf,
    destination: Option<PathBuf>,
    pub allow_pdf: bool,
    pub overwrite: bool,
    pub read_options: ReadOptions,
    pub sheets: Vec<String>,
    pub ocr: OcrMode,
    language: String,
}

impl ExportOptions {
    pub(crate) fn parse(fields: &mut Arguments<'_>) -> Result<Self, ToolFailure> {
        let source = std::path::absolute(fields.require("path")?).map_err(Error::from)?;
        let destination = fields
            .text("output_dir")?
            .map(std::path::absolute)
            .transpose()
            .map_err(Error::from)?;
        let allow_pdf = fields.flag("allow_pdf")?;
        let overwrite = fields.flag("overwrite")?;
        let content_policy = fields
            .text("content_policy")?
            .as_deref()
            .map(|value| {
                ContentPolicy::parse(value)
                    .ok_or("'content_policy' must be visible, complete, or sanitized.")
            })
            .transpose()?
            .unwrap_or_default();
        let sanitized = content_policy == ContentPolicy::Sanitized;
        let revisions = fields
            .text("revisions")?
            .as_deref()
            .map(|value| {
                RevisionMode::parse(value).ok_or("'revisions' must be final, markup, or reject.")
            })
            .transpose()?
            .unwrap_or(if sanitized {
                RevisionMode::Final
            } else {
                RevisionMode::Markup
            });
        let visual_inference = fields
            .text("visual_inference")?
            .as_deref()
            .map(|value| {
                VisualInferenceMode::parse(value)
                    .ok_or("'visual_inference' must be native-only, safe, or balanced.")
            })
            .transpose()?
            .unwrap_or_default();
        let allow_revision_sharing = fields.flag("allow_revision_sharing")?;
        let include_diagrams = !fields.flag("no_diagrams")?;
        let read_options = ReadOptions {
            content_policy,
            revisions,
            visual_inference,
            allow_revision_sharing,
            include_diagrams,
        };
        let sheets = fields
            .text("sheets")?
            .as_deref()
            .map(parse_sheet_names)
            .transpose()?
            .unwrap_or_default();
        let language = match fields.text("lang")?.as_deref() {
            Some("ja") => "jpn+eng",
            None | Some("en") => "eng",
            _ => return Err("'lang' must be ja or en.".into()),
        };
        let language = fields
            .text("ocr_language")?
            .unwrap_or_else(|| language.to_owned());
        let ocr = match fields.text("ocr")?.as_deref() {
            None | Some("off") => OcrMode::Off,
            Some("on") => OcrMode::On,
            Some("auto") => OcrMode::Auto,
            _ => return Err("'ocr' must be off, on or auto.".into()),
        };
        let ocr = match (sanitized, ocr) {
            (true, OcrMode::On) => {
                return Err(
                    Error::Unsupported("Sanitized export excludes OCR-derived text.").into(),
                );
            }
            (true, OcrMode::Auto) => OcrMode::Off,
            _ => ocr,
        };
        if ocr == OcrMode::On && (!allow_pdf || !sheets.is_empty()) {
            return Err("PDF OCR requires allow_pdf and no worksheet selection.".into());
        }
        if ocr == OcrMode::On && content_policy.includes_hidden() {
            return Err(
                "Complete content requires native text projection. Use OCR auto or off.".into(),
            );
        }
        Ok(Self {
            source,
            destination,
            allow_pdf,
            overwrite,
            read_options,
            sheets,
            ocr,
            language,
        })
    }

    pub(crate) fn destination(&self) -> Result<OutputDirectory, ToolFailure> {
        if let Some(path) = &self.destination {
            return Ok(OutputDirectory {
                path: path.clone(),
                temporary: None,
            });
        }
        let temp = tempfile::Builder::new()
            .prefix("docredock-mcp-")
            .tempdir()
            .map_err(Error::from)?;
        Ok(OutputDirectory {
            path: temp.path().to_owned(),
            temporary: Some(temp),
        })
    }

    pub(crate) fn is_pdf(&self) -> bool {
        let mut header = [0; 5];
        std::fs::metadata(&self.source).is_ok_and(|metadata| metadata.is_file())
            && std::fs::File::open(&self.source)
                .and_then(|mut source| source.read_exact(&mut header))
                .is_ok()
            && &header == b"%PDF-"
    }

    pub(crate) fn ocr_pdf(&self) -> Result<crate::Document, ToolFailure> {
        ocr::read_scanned_pdf(&self.source, &self.language).map_err(Into::into)
    }

    pub(crate) fn package_ocr(&self) -> Option<(&str, bool)> {
        (self.ocr != OcrMode::Off).then_some((self.language.as_str(), self.ocr == OcrMode::On))
    }
}

pub(crate) struct OutputDirectory {
    pub path: PathBuf,
    temporary: Option<tempfile::TempDir>,
}

impl OutputDirectory {
    pub(crate) fn keep(self) {
        if let Some(temp) = self.temporary {
            drop(temp.keep());
        }
    }
}

pub(crate) struct Arguments<'a>(BTreeMap<String, &'a RawValue>);

impl<'a> Arguments<'a> {
    pub(crate) fn new(raw: Option<&'a RawValue>) -> Result<Self, String> {
        struct UniqueFields;
        impl<'de> Visitor<'de> for UniqueFields {
            type Value = Arguments<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, &RawValue>()? {
                    if fields.insert(key.clone(), value).is_some() {
                        return Err(de::Error::custom(format!("Duplicate argument '{key}'.")));
                    }
                }
                Ok(Arguments(fields))
            }
        }
        match raw {
            Some(raw) if raw.get() != "null" => serde_json::Deserializer::from_str(raw.get())
                .deserialize_map(UniqueFields)
                .map_err(|error| format!("Invalid tool arguments: {error}")),
            _ => Ok(Self(BTreeMap::new())),
        }
    }

    pub(crate) fn require(&mut self, key: &str) -> Result<String, String> {
        self.text(key)?
            .ok_or_else(|| format!("'{key}' is required."))
    }

    pub(crate) fn text(&mut self, key: &str) -> Result<Option<String>, String> {
        self.0
            .remove(key)
            .map(|raw| {
                serde_json::from_str::<String>(raw.get())
                    .ok()
                    .filter(|text| !text.trim().is_empty() && !text.contains('\0'))
                    .ok_or_else(|| format!("'{key}' must be a nonempty string."))
            })
            .transpose()
    }

    pub(crate) fn flag(&mut self, key: &str) -> Result<bool, String> {
        self.0.remove(key).map_or(Ok(false), |raw| {
            serde_json::from_str(raw.get()).map_err(|_| format!("'{key}' must be a boolean."))
        })
    }

    pub(crate) fn number(&mut self, key: &str) -> Result<Option<usize>, String> {
        self.0
            .remove(key)
            .map(|raw| {
                raw.get()
                    .parse::<usize>()
                    .ok()
                    .filter(|&value| value <= i32::MAX as usize)
                    .ok_or_else(|| format!("'{key}' must be a nonnegative 32-bit integer."))
            })
            .transpose()
    }

    pub(crate) fn bounded_number(
        &mut self,
        key: &str,
        default: usize,
        min: usize,
        max: usize,
    ) -> Result<usize, String> {
        let value = self.number(key)?.unwrap_or(default);
        if !(min..=max).contains(&value) {
            return Err(format!("'{key}' must be between {min} and {max}."));
        }
        Ok(value)
    }

    pub(crate) fn finish(self) -> Result<(), String> {
        self.0.first_key_value().map_or(Ok(()), |(key, _)| {
            Err(format!("Unexpected argument '{key}'."))
        })
    }
}

pub fn export_summary(export: &Exported) -> Value {
    json!({
        "format": export.format.as_str(),
        "markdown_path": export.output_path.to_string_lossy(),
        "bytes": export.bytes_written,
    })
}

pub fn export_projection_summary(
    export: &Exported,
    options: ReadOptions,
    diagnostics: Vec<Value>,
    revisions: RevisionReport,
) -> Value {
    let mut summary = export_summary(export);
    summary["content_policy"] = json!(options.content_policy.as_str());
    summary["visual_inference"] = json!(options.visual_inference.as_str());
    summary["sharing_review"] = revisions.as_json(options.revisions);
    if revisions.final_table_grid_unresolved {
        summary["review_required"] = json!(true);
    }
    summary["diagnostics"] = json!(diagnostics);
    summary
}

pub(crate) fn mcp_export_summary(
    source: &Path,
    output_format: &str,
    export: &Exported,
    ocr_used: bool,
    mut summary: Value,
) -> Value {
    let package = output_format == "ai-package";
    let review = package
        || ocr_used
        || summary["sharing_review"]["required"] == true
        || summary["review_required"] == true;
    let written_with_warnings = review
        || summary["diagnostics"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|diagnostic| diagnostic["severity"] == "warning")
        });
    let result = export_result_row(
        source,
        &export.output_path,
        output_format,
        &summary,
        ocr_used,
        u8::from(written_with_warnings),
    );
    summary["schema"] = json!(EXPORT_SCHEMA);
    summary["results"] = json!([result]);
    summary["output_format"] = json!(output_format);
    summary["output_path"] = json!(export.output_path.to_string_lossy());
    summary["exit_code"] = json!(u8::from(written_with_warnings));
    summary["review_required"] = json!(review);
    if package {
        summary["package_path"] = json!(export.output_path.to_string_lossy());
    }
    summary
}

pub const EXPORT_SCHEMA: &str = "docredock.export.v2";

pub fn export_result_row(
    source: &Path,
    output: &Path,
    output_format: &str,
    summary: &Value,
    ocr_used: bool,
    exit_code: u8,
) -> Value {
    let projection_review = output_format == "ai-package" || ocr_used;
    let review = projection_review
        || summary["sharing_review"]["required"] == true
        || summary["review_required"] == true;
    let mut diagnostics: Vec<_> = summary["warnings"].as_array()
        .into_iter().flatten().filter_map(Value::as_str)
        .map(|message| json!({"code": "RustExportWarning", "severity": "warning", "message": message}))
        .collect();
    diagnostics.extend(
        summary["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned(),
    );
    if projection_review {
        let code = if ocr_used {
            "RustOcrProjection"
        } else {
            "RustTextProjection"
        };
        diagnostics.push(json!({"code": code, "severity": "warning"}));
    }
    let mut attention = Vec::new();
    let warning_count = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic["severity"] == "warning")
        .count();
    if warning_count != 0 {
        attention.push("warnings");
    }
    if review {
        attention.push("source_review");
    }
    json!({
        "input": source.to_string_lossy(), "output": output.to_string_lossy(),
        "format": summary["format"], "output_format": output_format, "exit_code": exit_code,
        "mode": summary["profile"].as_str().unwrap_or("readable"),
        "visual_inference": summary["visual_inference"].as_str().unwrap_or("native-only"),
        "content_policy": summary["content_policy"], "sharing_review": summary["sharing_review"],
        "review_required": review, "warning_count": warning_count, "needs_attention": !attention.is_empty(),
        "attention": attention,
        "diagnostics": diagnostics,
        "review": { "required": review }, "error": null,
        "sidecar": summary["sidecar_path"], "conversion": summary["conversion"], "ai_package": null,
    })
}

pub(crate) struct ToolFailure {
    code: &'static str,
    exit_code: u8,
    message: String,
}

impl From<Error> for ToolFailure {
    fn from(error: Error) -> Self {
        let code = match error {
            Error::Io(_) => "io_error",
            Error::InvalidInput(_) => "invalid_input",
            Error::InvalidDocument(_) => "invalid_document",
            Error::Unsupported(_) => "unsupported",
            Error::Exists(_) => "output_exists",
        };
        Self {
            code,
            exit_code: error.exit_code(),
            message: error.to_string(),
        }
    }
}

impl From<String> for ToolFailure {
    fn from(message: String) -> Self {
        Self {
            code: "invalid_input",
            exit_code: 2,
            message,
        }
    }
}

impl From<&str> for ToolFailure {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

impl ToolFailure {
    pub(crate) fn package(error: crate::model::BoxError) -> Self {
        Self {
            code: "invalid_package",
            exit_code: 3,
            message: error.to_string(),
        }
    }
}

pub(crate) fn failure(error: ToolFailure) -> Value {
    let structured = json!({"status": "error", "exit_code": error.exit_code,
        "error": {"code": error.code, "message": error.message}});
    let mut reply = tool_result(true, &[error.message]);
    reply["structuredContent"] = structured;
    reply
}

pub(crate) fn success(data: Value, extra: &[String]) -> Value {
    let content = data.to_string();
    if content.len() > 3 << 20 {
        return failure(Error::Unsupported("The result exceeds the MCP response limit.").into());
    }
    let mut texts = vec![content];
    texts.extend_from_slice(extra);
    let mut reply = tool_result(false, &texts);
    reply["structuredContent"] = data;
    reply
}

pub(crate) fn tool_result(error: bool, texts: &[String]) -> Value {
    let items: Vec<_> = texts
        .iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    json!({"isError": error, "content": items})
}

fn truncate_preview(markdown: &str, limit: usize) -> (String, bool) {
    let mut taken = 0;
    for (index, character) in markdown.char_indices() {
        taken += character.len_utf16();
        if taken > limit {
            return (markdown[..index].to_owned(), true);
        }
    }
    (markdown.to_owned(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_export_summary_marks_applied_ocr_for_review() {
        let source = Path::new("input.pdf");
        let export = Exported {
            output_path: PathBuf::from("input.md"),
            format: crate::Format::Pdf,
            bytes_written: 1,
        };
        let summary =
            mcp_export_summary(source, "markdown", &export, true, export_summary(&export));
        assert_eq!(summary["review_required"], true);
        assert_eq!(summary["exit_code"], 1);
        assert_eq!(
            summary["results"][0]["diagnostics"][0]["code"],
            "RustOcrProjection"
        );
        assert!(summary.get("package_path").is_none());
    }

    #[test]
    fn refuses_unknown_tools_and_tool_arguments_with_the_right_rpc_shape() {
        let mut tools = DocumentTools;
        assert_eq!(tools.call("missing", None).unwrap_err().code, -32602);
        let invalid: &RawValue =
            serde_json::from_str("{\"path\":\"ignored\",\"revisions\":\"all\"}").unwrap();
        let result = tools.call("export_markdown", Some(invalid)).unwrap();
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("revisions"));
        let wrong_type: &RawValue = serde_json::from_str(
            "{\"path\":\"ignored\",\"max_chars\":{\"$serde_json::private::Number\":\"1\"}}",
        )
        .unwrap();
        let result = tools.call("export_markdown", Some(wrong_type)).unwrap();
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("max_chars"));
    }

    #[test]
    fn sanitized_mcp_export_skips_auto_ocr_and_rejects_forced_ocr() {
        let auto: Box<RawValue> = serde_json::from_str(
            r#"{"path":"sample.pdf","allow_pdf":true,"content_policy":"sanitized","ocr":"auto"}"#,
        )
        .unwrap();
        let mut fields = Arguments::new(Some(&auto)).unwrap();
        let options = ExportOptions::parse(&mut fields).ok().unwrap();
        assert!(options.ocr == OcrMode::Off);
        let forced: Box<RawValue> = serde_json::from_str(
            r#"{"path":"sample.pdf","allow_pdf":true,"content_policy":"sanitized","ocr":"on"}"#,
        )
        .unwrap();
        let mut fields = Arguments::new(Some(&forced)).unwrap();
        let error = ExportOptions::parse(&mut fields).err().unwrap();
        assert!(error.message.contains("excludes OCR-derived text"));
    }

    #[test]
    fn the_preview_limit_keeps_a_supplementary_character_intact() {
        assert_eq!(truncate_preview("A🦀B", 2), ("A".into(), true));
        assert_eq!(truncate_preview("A🦀B", 3), ("A🦀".into(), true));
        assert_eq!(truncate_preview("A🦀B", 4), ("A🦀B".into(), false));
    }

    #[test]
    fn rejects_duplicate_review_flags_and_bounds_values_before_file_io() {
        let mut tools = DocumentTools;
        let duplicate: &RawValue = serde_json::from_str(
            r#"{"package":"missing","part":"part-0001","allow_review":false,"allow_review":true}"#,
        )
        .unwrap();
        let response = tools.call("package_read", Some(duplicate)).unwrap();
        assert_eq!(response["isError"], true);
        assert!(response["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Duplicate argument"));
        for (tool, raw, expected) in [
            (
                "read_source",
                r#"{"path":"missing","max_chars":200001}"#,
                "max_chars",
            ),
            (
                "package_read",
                r#"{"package":"missing","part":"part-0001","offset":2147483648}"#,
                "offset",
            ),
            (
                "export_ai_package",
                r#"{"path":"missing","chunk_chars":127}"#,
                "chunk_chars",
            ),
            ("read_source", r#"{"path":"missing","page":0}"#, "1-based"),
        ] {
            let args: &RawValue = serde_json::from_str(raw).unwrap();
            let reply = tools.call(tool, Some(args)).unwrap();
            assert_eq!(reply["isError"], true, "{reply}");
            assert!(
                reply["structuredContent"]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{reply}"
            );
        }
    }
}
