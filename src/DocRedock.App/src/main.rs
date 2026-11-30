use docredock_rust::{
    ai_package, export_document_markdown_to, export_inputs, export_targets, html, mcp, ocr,
    parse_sheet_names, restore,
    roundtrip_export::{self, Profile, SidecarForm},
    tools::{export_projection_summary, export_result_row, DocumentTools, EXPORT_SCHEMA},
    visual_inference::VisualInferenceMode,
    word_revisions::{RevisionMode, RevisionReport},
    workbook_review::{export_workbook_review, WorkbookReviewOptions},
    ContentPolicy, DocumentProjection, Error, ReadOptions, VERSION,
};
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

mod agents_cli;
mod doctor_cli;
mod licenses_cli;
mod package_cli;
mod render_cli;
mod revision_cli;
mod sidecar_cli;
mod source_cli;

const HELP: &str = "DocRedock Rust\n\n\
Usage:\n\
  docredock-rust export INPUT... [--format markdown|html|ai-package] [--output FILE|- | --output-dir DIR]\n\
    [--allow-pdf] [--ocr off|auto|on|LANGUAGE] [--ocr-lang LANGUAGE]\n\
    [--office-layout auto|source|structured] [--animate-3d]\n\
    [--ai-package dir|zip] [--chunk-chars N] [--token-estimate-multiplier N] [--sheets NAME,NAME] [--table-row-blocks]\n\
    [--profile readable|roundtrip|audit] [--sidecar dir|zip]\n\
    [--content-policy visible|complete|sanitized] [--revisions final|markup|reject] [--allow-revision-sharing]\n\
    [--visual-inference native-only|safe|balanced] [--no-diagrams] [--split-sheets] [--show-formulas]\n\
    [--keep-source-extension] [--recursive] [--force] [--quiet] [--json] [--fail-on-review]\n\
  docredock-rust ocr IMAGE [--language LANGUAGE]\n\
  docredock-rust doctor [--json] [--strict]\n\
  docredock-rust agents install|uninstall|status [--client all|claude|copilot|codex] [--dry-run] [--json]\n\
  docredock-rust restore INPUT.md [--output FILE] [--editable | --original-only | --allow-render-fallback] [--force] [--json]\n\
  docredock-rust preflight INPUT.md [--allow-render-fallback] [--json]\n\
  docredock-rust render INPUT.md --format docx|pptx|xlsx|pdf|html [--output FILE] [--template FILE]\n\
  docredock-rust diff INPUT.md [--json]\n\
  docredock-rust rebase INPUT.md --source DOCUMENT [--output NEW.md] [--json]\n\
  docredock-rust verify INPUT.md|SIDECAR|BUNDLE [--json]\n\
  docredock-rust rules\n\
  docredock-rust licenses [--json] [--verify]  (verify bundled source data)\n\
  docredock-rust migrate INPUT.md --to-schema 1.1\n\
  docredock-rust inspect INPUT [--json]\n\
  docredock-rust pack INPUT.md [--sidecar] [--output FILE] [--force] [--json]\n\
  docredock-rust pack INPUT.md --sidecar --in-place [--json]\n\
  docredock-rust unpack SIDECAR|BUNDLE [--output NEW_DIR] [--json]\n\
  docredock-rust unpack SIDECAR --in-place [--json]\n\
  docredock-rust package review PACKAGE [--json] [--fail-on-review] [--require-hidden-review]\n\
  docredock-rust package search PACKAGE QUERY [--json] [--allow-review] [--require-hidden-review]\n\
  docredock-rust package read PACKAGE --part ID [--json] [--with-sources] [--allow-review] [--require-hidden-review]\n\
  docredock-rust source INPUT [--part NAME | --node ID | --sheet NAME | --slide N | --page N | --image NAME [--output FILE] [--force]]\n\
  docredock-rust mcp\n\
  docredock-rust --version\n\n\
Extracts text and tables from DOCX, XLSX, PPTX and text PDFs into Markdown.\n\
The output defaults to INPUT's directory. --allow-pdf enables PDF input.\n";

struct ExportArgs {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    keep_source_extension: bool,
    recursive: bool,
    allow_pdf: bool,
    overwrite: bool,
    json: bool,
    quiet: bool,
    fail_on_review: bool,
    read_options: ReadOptions,
    format: ExportFormat,
    office_layout: html::Layout,
    animate_3d: bool,
    chunk_chars: usize,
    token_estimate_multiplier: f64,
    sheets: Vec<String>,
    table_row_blocks: bool,
    show_formulas: bool,
    ocr: ExportOcr,
    ocr_language: String,
    profile: Option<Profile>,
    sidecar: SidecarForm,
}

struct Conversion {
    output_path: PathBuf,
    summary: Value,
    ocr_used: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportOcr {
    Off,
    Auto,
    On,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Markdown,
    Html,
    AiPackageZip,
    AiPackageDirectory,
    WorkbookReview,
}

impl ExportFormat {
    fn contract_name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::AiPackageDirectory | Self::AiPackageZip => "ai-package",
            Self::WorkbookReview => "markdown-review",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Markdown => ".md",
            Self::Html => ".html",
            Self::AiPackageZip => ".ai.zip",
            Self::AiPackageDirectory => "-package",
            Self::WorkbookReview => ".review",
        }
    }

    fn is_ai_package(self) -> bool {
        matches!(self, Self::AiPackageZip | Self::AiPackageDirectory)
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let out = io::stdout();
    let err = io::stderr();
    let mut output = out.lock();
    let mut errors = err.lock();
    match run(&args, &mut output, &mut errors) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let _ = writeln!(errors, "{error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let Some(command) = args.first() else {
        out.write_all(HELP.as_bytes())?;
        return Ok(0);
    };
    if command == "--version" {
        writeln!(out, "DocRedock {VERSION}")?;
        return Ok(0);
    }
    if matches!(command.to_str(), Some("help" | "-h" | "--help"))
        || args.get(1) == Some(&OsString::from("--help"))
        || args.get(1) == Some(&OsString::from("-h"))
    {
        out.write_all(HELP.as_bytes())?;
        return Ok(0);
    }
    if cfg!(feature = "release-cli")
        && !experimental_enabled()
        && matches!(
            command.to_str(),
            Some(
                "restore"
                    | "preflight"
                    | "render"
                    | "diff"
                    | "rebase"
                    | "pack"
                    | "unpack"
                    | "migrate"
            )
        )
    {
        writeln!(
            err,
            "This command requires DOCREDOCK_ENABLE_EXPERIMENTAL=1."
        )?;
        return Ok(4);
    }
    if command == "mcp" {
        if args.len() != 1 {
            writeln!(err, "mcp does not accept arguments.")?;
            return Ok(2);
        }
        mcp::serve(io::stdin().lock(), out, VERSION, &mut DocumentTools)?;
        return Ok(0);
    }
    if command == "agents" {
        return agents_cli::run(&args[1..], out, err);
    }
    if command == "hook" {
        return agents_cli::hook(&args[1..], io::stdin().lock(), out, err);
    }
    if command == "restore" {
        return run_restore(&args[1..], out, err);
    }
    if command == "preflight" {
        return run_preflight(&args[1..], out, err);
    }
    if let Some(cmd @ ("diff" | "rebase")) = command.to_str() {
        return revision_cli::run(cmd, &args[1..], out, err);
    }
    if command == "render" {
        return render_cli::run(&args[1..], out, err);
    }
    if command == "rules" {
        if args.len() != 1 {
            writeln!(err, "rules does not accept arguments.")?;
            return Ok(2);
        }
        let rules = include_str!("../../../docs/DRMD_AI_EDITING_RULES.md");
        out.write_all(rules.as_bytes())?;
        if !rules.ends_with('\n') {
            writeln!(out)?;
        }
        return Ok(0);
    }
    if let Some(operation) = match command.to_str() {
        Some("verify") => Some(sidecar_cli::Operation::Verify),
        Some("migrate") => Some(sidecar_cli::Operation::Migrate),
        Some("inspect") => Some(sidecar_cli::Operation::Inspect),
        Some("pack") => Some(sidecar_cli::Operation::Pack),
        Some("unpack") => Some(sidecar_cli::Operation::Unpack),
        _ => None,
    } {
        return sidecar_cli::run(operation, &args[1..], out, err);
    }
    if command == "ocr" {
        return run_ocr(&args[1..], out, err);
    }
    if command == "doctor" {
        return doctor_cli::run(&args[1..], out, err);
    }
    if command == "licenses" {
        return licenses_cli::run(&args[1..], out, err);
    }
    if command == "package" {
        return package_cli::run(&args[1..], out, err);
    }
    if command == "source" {
        return source_cli::run(&args[1..], out, err);
    }
    if command != "export" {
        writeln!(err, "Unknown command: {}", command.to_string_lossy())?;
        return Ok(2);
    }
    let export = match parse_export(&args[1..]) {
        Ok(export) => export,
        Err(message) => {
            writeln!(err, "{message}")?;
            if args[1..]
                .iter()
                .take_while(|arg| arg.as_os_str() != "--")
                .any(|arg| arg == "--json")
            {
                writeln!(
                    out,
                    "{}",
                    json!({
                        "schema": EXPORT_SCHEMA, "results": [], "exit_code": 2,
                        "error": {"code": "invalid_input", "message": message, "exit_code": 2},
                    })
                )?;
            }
            return Ok(2);
        }
    };
    if cfg!(feature = "release-cli") && !experimental_enabled() && export.profile.is_some() {
        let message = "This export profile requires DOCREDOCK_ENABLE_EXPERIMENTAL=1.";
        writeln!(err, "{message}")?;
        if export.json {
            let results: Vec<_> = export
                .inputs
                .iter()
                .map(|input| {
                    export_failure_row(input, export.format, 4, "experimental_disabled", message)
                })
                .collect();
            writeln!(
                out,
                "{}",
                json!({"schema": EXPORT_SCHEMA, "results": results, "exit_code": 4})
            )?;
        }
        return Ok(4);
    }
    run_export(&export, out, err)
}

fn experimental_enabled() -> bool {
    std::env::var_os("DOCREDOCK_ENABLE_EXPERIMENTAL").as_deref() == Some(OsStr::new("1"))
}

fn run_export(export: &ExportArgs, out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let mut refuse = |inputs: &[PathBuf], message: &str| {
        writeln!(err, "{message}")?;
        if export.json {
            let results: Vec<_> = inputs
                .iter()
                .map(|input| export_failure_row(input, export.format, 2, "invalid_input", message))
                .collect();
            writeln!(
                out,
                "{}",
                json!({"schema": EXPORT_SCHEMA, "results": results, "exit_code": 2})
            )?;
        }
        Ok(2)
    };
    use export_inputs::BatchInput;
    let discovered =
        match export_inputs::discover_batch(&export.inputs, export.allow_pdf, export.recursive) {
            Ok(discovered) => discovered,
            Err(message) => return refuse(&export.inputs, &message),
        };
    let sources: Vec<_> = discovered
        .iter()
        .filter_map(|entry| match entry {
            BatchInput::File(path) => Some(path.clone()),
            BatchInput::Failed { .. } => None,
        })
        .collect();
    let (targets, plan_error) = if sources.is_empty() {
        (Vec::new(), None)
    } else {
        match plan_export(export, &sources) {
            Ok(targets) => (targets, None),
            Err(message) => {
                writeln!(err, "{message}")?;
                (Vec::new(), Some(message))
            }
        }
    };
    if targets
        .first()
        .is_some_and(|target| target == Path::new("-"))
    {
        let source = &sources[0];
        let content = match export.format {
            ExportFormat::Markdown => {
                markdown_document(export, source).and_then(|(projected, used)| {
                    docredock_rust::render_document_markdown(&projected.document).map(|text| {
                        (
                            text,
                            used,
                            projected.diagnostics(export.read_options.revisions),
                            projected.revisions,
                        )
                    })
                })
            }
            ExportFormat::Html => html::render_html_with_model_playback(
                source,
                export.allow_pdf,
                export.office_layout,
                &export.sheets,
                export.read_options,
                export.animate_3d,
            )
            .map(|(_, html, diagnostics, revisions)| (html, false, diagnostics, revisions)),
            ExportFormat::AiPackageZip
            | ExportFormat::AiPackageDirectory
            | ExportFormat::WorkbookReview => {
                unreachable!("package cannot target stdout")
            }
        };
        return match content {
            Ok((content, ocr_used, diagnostics, revisions)) => {
                out.write_all(content.as_bytes())?;
                review_exit_code(
                    export,
                    ocr_used
                        || revisions.sharing_required(export.read_options.revisions)
                        || revisions.final_table_grid_unresolved,
                    &diagnostics,
                    err,
                )
            }
            Err(error) => {
                writeln!(err, "{error}")?;
                Ok(error.exit_code())
            }
        };
    }
    let mut exit_code = 0;
    let mut review_exit = 0;
    let mut results = Vec::new();
    let mut targets = targets.iter();
    for entry in &discovered {
        let (source, failure) = match entry {
            BatchInput::File(path) => (path, plan_error.as_deref()),
            BatchInput::Failed { path, message } => {
                writeln!(err, "{message}")?;
                (path, Some(message.as_str()))
            }
        };
        if let Some(message) = failure {
            exit_code = exit_code.max(2);
            if export.json {
                results.push(export_failure_row(
                    source,
                    export.format,
                    2,
                    "invalid_input",
                    message,
                ));
            }
            continue;
        }
        let target = targets
            .next()
            .expect("eligible input has a preflighted target");
        let result = export_one(export, source, target);
        match result {
            Ok(result) => {
                let diagnostics = result.summary["diagnostics"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice);
                let code = review_exit_code(
                    export,
                    result.ocr_used
                        || export.format.is_ai_package()
                        || result.summary["sharing_review"]["required"] == true
                        || result.summary["review_required"] == true,
                    diagnostics,
                    err,
                )?;
                review_exit = review_exit.max(code);
                if export.json {
                    let mut row = export_result_row(
                        source,
                        &result.output_path,
                        export.format.contract_name(),
                        &result.summary,
                        result.ocr_used,
                        code,
                    );
                    row["export"] = result.summary;
                    results.push(row);
                } else if !export.quiet {
                    writeln!(out, "{}", result.output_path.display())?;
                }
            }
            Err(error) => {
                let code = error.exit_code();
                exit_code = exit_code.max(code);
                writeln!(err, "{error}")?;
                if export.json {
                    let kind = match error {
                        Error::Io(_) | Error::InvalidInput(_) => "invalid_input",
                        Error::Exists(_) => "output_exists",
                        Error::InvalidDocument(_) => "validation_failed",
                        Error::Unsupported(_) => "unsupported",
                    };
                    results.push(export_failure_row(
                        source,
                        export.format,
                        code,
                        kind,
                        &error.to_string(),
                    ));
                }
            }
        }
    }
    if exit_code == 0 {
        exit_code = review_exit;
    }
    if export.json {
        let mut report =
            json!({"schema": EXPORT_SCHEMA, "results": results, "exit_code": exit_code});
        // Keep the early standalone CLI's single-output summary available during cutover.
        if sources.len() == 1
            && matches!(exit_code, 0 | 1 | 11)
            && report["results"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1)
        {
            report["export"] = report["results"][0]["export"].clone();
        }
        writeln!(out, "{report}")?;
    }
    Ok(exit_code)
}

fn review_exit_code(
    export: &ExportArgs,
    requires_review: bool,
    diagnostics: &[Value],
    err: &mut impl Write,
) -> io::Result<u8> {
    if !export.quiet && !export.json {
        for diagnostic in diagnostics {
            if let (Some(code), Some(message)) =
                (diagnostic["code"].as_str(), diagnostic["message"].as_str())
            {
                writeln!(err, "{code}: {message}")?;
            }
        }
    }
    if !export.fail_on_review || !requires_review {
        return Ok(u8::from(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic["severity"] == "warning"),
        ));
    }
    if !export.quiet && !export.json {
        writeln!(
            err,
            "Review required. Compare the output with the source before using it."
        )?;
    }
    Ok(11)
}

fn export_one(export: &ExportArgs, source: &Path, target: &Path) -> Result<Conversion, Error> {
    if let Some(profile) = export.profile {
        let result = roundtrip_export::export_roundtrip_to(
            source,
            target,
            export.allow_pdf,
            export.overwrite,
            profile,
            export.sidecar,
        )?;
        let summary = json!({
            "format": result.format.as_str(),
            "markdown_path": result.output_path.to_string_lossy(),
            "bytes": result.bytes_written,
            "sidecar_path": result.sidecar_path.to_string_lossy(),
            "profile": profile.as_str(),
            "editable": result.editable,
            "warnings": result.warnings,
        });
        return Ok(Conversion {
            output_path: result.output_path,
            summary,
            ocr_used: false,
        });
    }
    if export.format == ExportFormat::WorkbookReview {
        let review = export_workbook_review(
            source,
            target,
            &WorkbookReviewOptions {
                sheets: &export.sheets,
                content_policy: export.read_options.content_policy,
                overwrite: export.overwrite,
                show_formulas: export.show_formulas,
                omit_images: false,
                visual_inference: export.read_options.visual_inference,
                include_diagrams: export.read_options.include_diagrams,
            },
        )?;
        let summary = json!({
            "format": "xlsx", "markdown_path": review.output_path.to_string_lossy(), "bytes": review.bytes_written,
            "content_policy": export.read_options.content_policy.as_str(), "visual_inference": export.read_options.visual_inference.as_str(),
            "diagnostics": review.diagnostics, "review_required": review.review_required, "conversion": review.conversion,
        });
        return Ok(Conversion {
            output_path: review.output_path,
            summary,
            ocr_used: false,
        });
    }
    let mut ocr_used = false;
    let mut diagnostics = Vec::new();
    let mut revisions = RevisionReport::default();
    let result = match export.format {
        ExportFormat::Markdown => {
            markdown_document(export, source).and_then(|(projected, used)| {
                ocr_used = used;
                diagnostics = projected.diagnostics(export.read_options.revisions);
                revisions = projected.revisions;
                export_document_markdown_to(source, target, export.overwrite, &projected.document)
                    .map(|(export, _)| export)
            })
        }
        ExportFormat::Html => {
            let (output, report, tracked) = html::export_html_to_with_model_playback(
                source,
                target,
                export.allow_pdf,
                export.overwrite,
                export.office_layout,
                &export.sheets,
                export.read_options,
                export.animate_3d,
            )?;
            diagnostics = report;
            revisions = tracked;
            Ok(output)
        }
        ExportFormat::AiPackageZip | ExportFormat::AiPackageDirectory => {
            let result = ai_package::export_with_read_options(
                source,
                target,
                export.allow_pdf,
                export.overwrite && export.format == ExportFormat::AiPackageZip,
                ai_package::ProjectionOptions {
                    target_chars: export.chunk_chars,
                    sheets: &export.sheets,
                    table_row_blocks: export.table_row_blocks,
                    token_estimate_multiplier: export.token_estimate_multiplier,
                    sanitized: export.read_options.content_policy == ContentPolicy::Sanitized,
                    ocr: (export.ocr != ExportOcr::Off)
                        .then_some((export.ocr_language.as_str(), export.ocr == ExportOcr::On)),
                    folder: export.format == ExportFormat::AiPackageDirectory,
                },
                export.read_options,
            )?;
            ocr_used = result.ocr_used;
            diagnostics = result.diagnostics;
            revisions = result.revisions;
            Ok(result.export)
        }
        ExportFormat::WorkbookReview => unreachable!("review output was produced separately"),
    }?;
    let summary = export_projection_summary(&result, export.read_options, diagnostics, revisions);
    Ok(Conversion {
        output_path: result.output_path,
        summary,
        ocr_used,
    })
}

fn markdown_document(
    export: &ExportArgs,
    source: &Path,
) -> Result<(DocumentProjection, bool), Error> {
    if export.ocr == ExportOcr::On {
        return ocr::read_scanned_pdf(source, &export.ocr_language)
            .map(|document| (DocumentProjection::from_document(document), true));
    }
    let (projected, ocr_used) = docredock_rust::read_document_with_office_ocr(
        source,
        export.allow_pdf,
        &export.sheets,
        export.read_options,
        (export.ocr == ExportOcr::Auto).then_some(export.ocr_language.as_str()),
    )?;
    if export.ocr == ExportOcr::Auto
        && projected.hidden_items == 0
        && ocr::needs_pdf_ocr(&projected.document)
    {
        ocr::read_scanned_pdf(source, &export.ocr_language)
            .map(|document| (DocumentProjection::from_document(document), true))
    } else {
        Ok((projected, ocr_used))
    }
}

fn plan_export(export: &ExportArgs, sources: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let batch = export.inputs.len() > 1
        || std::fs::metadata(&export.inputs[0]).is_ok_and(|metadata| metadata.is_dir());
    if let Some(output) = &export.output {
        if batch {
            return Err("--output is for one input file. Use --output-dir for a batch.".into());
        }
        if output != Path::new("-") {
            validate_targets(export, sources, std::slice::from_ref(output))?;
        }
        return Ok(vec![output.clone()]);
    }
    let targets = sources
        .iter()
        .map(|source| {
            export_targets::output_path(
                source,
                export.output_dir.as_deref(),
                export.format.suffix(),
                export.keep_source_extension,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate_targets(export, sources, &targets)?;
    Ok(targets)
}

fn validate_targets(
    export: &ExportArgs,
    sources: &[PathBuf],
    targets: &[PathBuf],
) -> Result<(), String> {
    let sidecars = targets
        .iter()
        .filter(|_| export.profile.is_some())
        .map(|path| path.with_extension("drmd"));
    export_targets::validate(sources, targets.iter().cloned().chain(sidecars))
}

fn export_failure_row(
    source: &Path,
    format: ExportFormat,
    code: u8,
    kind: &str,
    message: &str,
) -> Value {
    json!({
        "input": source.to_string_lossy(), "output": null, "exit_code": code,
        "format": null, "output_format": format.contract_name(), "mode": null, "visual_inference": null,
        "review_required": false, "warning_count": 0, "needs_attention": true,
        "attention": ["failed"], "diagnostics": [], "review": null,
        "error": {"code": kind, "message": message}
    })
}

fn parse_export(args: &[OsString]) -> Result<ExportArgs, String> {
    let mut inputs = Vec::new();
    let (mut output, mut output_dir) = (None, None);
    let (mut keep_source_extension, mut recursive) = (false, false);
    let mut allow_pdf = experimental_enabled();
    let (mut overwrite, mut json, mut positional_only) = (false, false, false);
    let mut quiet = false;
    let mut fail_on_review = false;
    let mut content_policy = None;
    let mut revision_mode = None;
    let mut visual_inference = None;
    let mut include_diagrams = true;
    let mut allow_revision_sharing = false;
    let mut split_sheets = false;
    let mut show_formulas = false;
    let mut args = args.iter();
    let mut format = None;
    let mut office_layout = None;
    let mut animate_3d = false;
    let (mut profile, mut sidecar) = (None, None);
    let mut chunk_chars = None;
    let mut token_estimate_multiplier = None;
    let mut sheets = None;
    let mut table_row_blocks = false;
    let mut ocr = None;
    let mut ocr_language = None;
    while let Some(arg) = args.next() {
        if !positional_only {
            match arg.to_str() {
                Some("--") => {
                    positional_only = true;
                    continue;
                }
                Some("--allow-pdf") => {
                    allow_pdf = true;
                    continue;
                }
                Some("--animate-3d") => {
                    animate_3d = true;
                    continue;
                }
                Some("--force") => {
                    overwrite = true;
                    continue;
                }
                Some("--json") => {
                    json = true;
                    continue;
                }
                Some("--quiet") => {
                    quiet = true;
                    continue;
                }
                Some("--fail-on-review") => {
                    fail_on_review = true;
                    continue;
                }
                Some("--allow-revision-sharing") => {
                    allow_revision_sharing = true;
                    continue;
                }
                Some("--split-sheets") => {
                    split_sheets = true;
                    continue;
                }
                Some("--show-formulas") => {
                    show_formulas = true;
                    continue;
                }
                Some("--no-diagrams") => {
                    include_diagrams = false;
                    continue;
                }
                Some("--keep-source-extension") => {
                    keep_source_extension = true;
                    continue;
                }
                Some("--recursive") => {
                    recursive = true;
                    continue;
                }
                Some("--table-row-blocks") => {
                    table_row_blocks = true;
                    continue;
                }
                Some(
                    "--format"
                    | "--ai-package"
                    | "--office-layout"
                    | "--chunk-chars"
                    | "--ocr"
                    | "--profile"
                    | "--sidecar"
                    | "--sheets"
                    | "--ocr-lang"
                    | "--content-policy"
                    | "--revisions"
                    | "--visual-inference"
                    | "--token-estimate-multiplier",
                ) => {
                    let option = arg.to_str().expect("matched a text option");
                    let value = args
                        .next()
                        .filter(|value| !is_option(value))
                        .and_then(|value| value.to_str())
                        .ok_or_else(|| format!("Option '{option}' requires a value."))?;
                    match option {
                        "--format" => {
                            format = Some(match value.trim().to_ascii_lowercase().as_str() {
                                "markdown" | "md" => ExportFormat::Markdown,
                                "html" => ExportFormat::Html,
                                "ai-package" => ExportFormat::AiPackageZip,
                                _ => {
                                    return Err(
                                        "Use markdown, html or ai-package for --format.".into()
                                    );
                                }
                            });
                        }
                        "--ai-package" => {
                            format = Some(match value {
                                "dir" => ExportFormat::AiPackageDirectory,
                                "zip" => ExportFormat::AiPackageZip,
                                _ => return Err("Use dir or zip for --ai-package.".into()),
                            })
                        }
                        "--office-layout" => {
                            office_layout =
                                Some(html::Layout::parse(value).ok_or("Invalid --office-layout.")?)
                        }
                        "--chunk-chars" => {
                            chunk_chars = Some(
                                value
                                    .parse()
                                    .ok()
                                    .filter(|n| (128..=1_000_000).contains(n))
                                    .ok_or("--chunk-chars must be between 128 and 1000000.")?,
                            )
                        }
                        "--ocr" => ocr = Some(value.to_owned()),
                        "--token-estimate-multiplier" => {
                            let margin = value
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .filter(|&value| ai_package::supports_token_estimate_multiplier(value))
                                .ok_or("--token-estimate-multiplier must be a number between 1 and 100.")?;
                            if token_estimate_multiplier.replace(margin).is_some() {
                                return Err("Specify --token-estimate-multiplier only once.".into());
                            }
                        }
                        "--ocr-lang" => ocr_language = Some(value.to_owned()),
                        "--content-policy" => {
                            let value = ContentPolicy::parse(value).ok_or(
                                "--content-policy must be visible, complete, or sanitized.",
                            )?;
                            if content_policy.replace(value).is_some() {
                                return Err("Specify --content-policy only once.".into());
                            }
                        }
                        "--revisions" => {
                            let mode = RevisionMode::parse(value)
                                .ok_or("--revisions must be final, markup, or reject.")?;
                            if revision_mode.replace(mode).is_some() {
                                return Err("Specify --revisions only once.".into());
                            }
                        }
                        "--visual-inference" => {
                            let mode = VisualInferenceMode::parse(value).ok_or(
                                "--visual-inference must be native-only, safe, or balanced.",
                            )?;
                            if visual_inference.replace(mode).is_some() {
                                return Err("Specify --visual-inference only once.".into());
                            }
                        }
                        "--sheets" => {
                            if sheets.is_some() {
                                return Err("Specify --sheets only once.".into());
                            }
                            sheets =
                                Some(parse_sheet_names(value).map_err(|error| error.to_string())?);
                        }
                        "--profile" => {
                            profile = match value {
                                "readable" => None,
                                "roundtrip" => Some(Profile::RoundTrip),
                                "audit" => Some(Profile::Audit),
                                _ => {
                                    return Err(
                                        "Use readable, roundtrip or audit for --profile.".into()
                                    );
                                }
                            }
                        }
                        "--sidecar" => {
                            sidecar = Some(match value {
                                "dir" => SidecarForm::Directory,
                                "zip" => SidecarForm::Zip,
                                _ => return Err("Use dir or zip for --sidecar.".into()),
                            });
                        }
                        _ => unreachable!(),
                    }
                    continue;
                }
                Some(value) if value.starts_with("--sheets=") => {
                    if sheets.is_some() {
                        return Err("Specify --sheets only once.".into());
                    }
                    sheets = Some(
                        parse_sheet_names(&value["--sheets=".len()..])
                            .map_err(|error| error.to_string())?,
                    );
                    continue;
                }
                Some("--output-dir" | "--output" | "-o") => {
                    let option = arg.to_str().expect("matched an output option");
                    let path = args
                        .next()
                        .filter(|value| !value.is_empty() && !is_option(value))
                        .ok_or_else(|| format!("Option '{option}' requires a path."))?;
                    if option == "--output-dir" {
                        output_dir = Some(PathBuf::from(path));
                    } else {
                        output = Some(PathBuf::from(path));
                    }
                    continue;
                }
                Some(value) if value.starts_with("--output-dir=") => {
                    let directory = &value["--output-dir=".len()..];
                    if directory.is_empty() {
                        return Err("Option '--output-dir' requires a directory.".into());
                    }
                    output_dir = Some(PathBuf::from(directory));
                    continue;
                }
                Some(value) if value.starts_with("--output=") => {
                    let path = &value["--output=".len()..];
                    if path.is_empty() {
                        return Err("Option '--output' requires a path.".into());
                    }
                    output = Some(PathBuf::from(path));
                    continue;
                }
                _ if is_option(arg) => {
                    return Err(format!("Unknown option: {}", arg.to_string_lossy()));
                }
                _ => {}
            }
        }
        inputs.push(PathBuf::from(arg));
    }
    if inputs.is_empty() || inputs.iter().any(|path| path.as_os_str().is_empty()) {
        return Err("export requires an input file or directory.".into());
    }
    if output.is_some() && output_dir.is_some() {
        return Err("Use either --output or --output-dir.".into());
    }
    let format = format.unwrap_or_else(|| {
        if output
            .as_deref()
            .and_then(Path::extension)
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
            })
        {
            ExportFormat::Html
        } else {
            ExportFormat::Markdown
        }
    });
    let format = if split_sheets {
        if inputs.len() != 1
            || inputs[0].is_dir()
            || output_dir.is_some()
            || output.as_deref() == Some(Path::new("-"))
            || format != ExportFormat::Markdown
            || profile.is_some()
        {
            return Err(
                "--split-sheets requires one XLSX input, readable Markdown and a review directory."
                    .into(),
            );
        }
        ExportFormat::WorkbookReview
    } else {
        format
    };
    if show_formulas && !split_sheets {
        return Err("--show-formulas requires --split-sheets in this converter.".into());
    }
    let ocr = match ocr.as_deref() {
        None | Some("off") => ExportOcr::Off,
        Some("auto") => ExportOcr::Auto,
        Some("on") => ExportOcr::On,
        Some(language) if ocr_language.is_none() => {
            ocr_language = Some(language.to_owned());
            ExportOcr::On
        }
        Some(_) => return Err("Use --ocr on with --ocr-lang.".into()),
    };
    if output.as_deref() == Some(Path::new("-")) && (json || format.is_ai_package()) {
        return Err("--output - requires Markdown or HTML without --json.".into());
    }
    if sidecar.is_some() && profile.is_none() {
        return Err("--sidecar requires --profile roundtrip or audit.".into());
    }
    if profile.is_some()
        && (format != ExportFormat::Markdown
            || ocr != ExportOcr::Off
            || output.as_deref() == Some(Path::new("-")))
    {
        return Err(
            "Round-trip and audit profiles require Markdown file output without OCR.".into(),
        );
    }
    if office_layout.is_some() && format != ExportFormat::Html {
        return Err("--office-layout requires --format html.".into());
    }
    let content_policy = content_policy.unwrap_or_default();
    if animate_3d
        && (format != ExportFormat::Html
            || content_policy != ContentPolicy::Visible
            || office_layout == Some(html::Layout::Structured))
    {
        return Err("--animate-3d requires visible source HTML output.".into());
    }
    let sanitized = content_policy == ContentPolicy::Sanitized;
    if profile.is_some() && (revision_mode.is_some() || allow_revision_sharing) {
        return Err("Revision policies apply to readable exports.".into());
    }
    let read_options = ReadOptions {
        content_policy,
        revisions: revision_mode.unwrap_or(if sanitized {
            RevisionMode::Final
        } else {
            RevisionMode::Markup
        }),
        allow_revision_sharing,
        visual_inference: visual_inference.unwrap_or_default(),
        include_diagrams,
    };
    let ocr = match (sanitized, ocr) {
        (true, ExportOcr::On) => return Err("Sanitized export excludes OCR-derived text.".into()),
        (true, ExportOcr::Auto) => ExportOcr::Off,
        _ => ocr,
    };
    if sanitized && profile.is_some() {
        return Err("Sanitized export cannot include an original document sidecar.".into());
    }
    if content_policy != ContentPolicy::Visible && format == ExportFormat::Html {
        if office_layout == Some(html::Layout::Source) {
            return Err(format!(
                "{} HTML requires the structured layout.",
                if sanitized { "Sanitized" } else { "Complete" }
            ));
        }
        office_layout = Some(html::Layout::Structured);
    }
    if content_policy.includes_hidden() && ocr == ExportOcr::On {
        return Err(
            "Complete content requires native text projection. Use OCR auto or off.".into(),
        );
    }
    if chunk_chars.is_some() && !format.is_ai_package() {
        return Err("--chunk-chars requires --format ai-package.".into());
    }
    if table_row_blocks && !format.is_ai_package() {
        return Err("--table-row-blocks requires AI package output.".into());
    }
    if token_estimate_multiplier.is_some() && !format.is_ai_package() {
        return Err("--token-estimate-multiplier requires AI package output.".into());
    }
    if sheets.is_some() && (profile.is_some() || ocr == ExportOcr::On) {
        return Err("--sheets requires a readable export without forced PDF OCR.".into());
    }
    if (ocr == ExportOcr::On && !allow_pdf)
        || (ocr != ExportOcr::Off && format == ExportFormat::Html)
    {
        return Err("PDF OCR requires --allow-pdf and Markdown or AI package output.".into());
    }
    Ok(ExportArgs {
        inputs,
        output,
        output_dir,
        keep_source_extension,
        recursive,
        allow_pdf,
        overwrite,
        json,
        quiet,
        fail_on_review,
        read_options,
        format,
        office_layout: office_layout.unwrap_or_default(),
        animate_3d,
        chunk_chars: chunk_chars.unwrap_or(12_000),
        token_estimate_multiplier: token_estimate_multiplier.unwrap_or(1.0),
        sheets: sheets.unwrap_or_default(),
        table_row_blocks,
        show_formulas,
        ocr,
        ocr_language: ocr_language.unwrap_or_else(|| "jpn+eng".into()),
        profile,
        sidecar: sidecar.unwrap_or(SidecarForm::Directory),
    })
}

fn run_preflight(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let Some(path) = args
        .first()
        .filter(|path| !path.is_empty() && !is_option(path))
    else {
        writeln!(
            err,
            "Use preflight INPUT.md [--allow-render-fallback] [--json]."
        )?;
        return Ok(2);
    };
    let (mut json_output, mut fallback) = (false, false);
    for flag in &args[1..] {
        match flag.to_str() {
            Some("--json") if !json_output => json_output = true,
            Some("--allow-render-fallback") if !fallback => fallback = true,
            _ => {
                writeln!(
                    err,
                    "Use preflight INPUT.md [--allow-render-fallback] [--json]."
                )?;
                return Ok(2);
            }
        }
    }
    let path = Path::new(path);
    let result = if fallback {
        restore::preflight_with_render_fallback(path)
    } else {
        restore::preflight(path)
    };
    match result {
        Ok(bytes) => {
            if json_output {
                writeln!(out, "{}", json!({"can_restore": true, "bytes": bytes}))?;
            } else {
                writeln!(out, "Trial restore passed ({bytes} bytes).")?;
            }
            Ok(0)
        }
        Err(error) => {
            if json_output {
                writeln!(
                    out,
                    "{}",
                    json!({"can_restore": false, "error": error.to_string()})
                )?;
            } else {
                writeln!(err, "{error}")?;
            }
            Ok(error.exit_code())
        }
    }
}

fn run_restore(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let Some(input) = args
        .first()
        .filter(|input| !is_option(input) && !input.is_empty())
    else {
        writeln!(err, "restore requires a Markdown path.")?;
        return Ok(2);
    };
    let (mut result_path, mut overwrite, mut editable, mut original, mut as_json) =
        (None, false, false, false, false);
    let mut fallback = false;
    let mut options = args[1..].iter();
    while let Some(option) = options.next() {
        match option.to_str() {
            Some("--force") => overwrite = true,
            Some("--editable") => editable = true,
            Some("--original-only") => original = true,
            Some("--json") => as_json = true,
            Some("--output" | "-o") => {
                let Some(path) = options
                    .next()
                    .filter(|path| !path.is_empty() && !is_option(path))
                else {
                    writeln!(err, "--output requires a path.")?;
                    return Ok(2);
                };
                if result_path.replace(Path::new(path)).is_some() {
                    writeln!(err, "Specify --output only once.")?;
                    return Ok(2);
                }
            }
            Some("--strict") => {
                writeln!(
                    err,
                    "--strict was removed because Markdown validation is always enabled."
                )?;
                return Ok(2);
            }
            Some("--allow-render-fallback") => fallback = true,
            Some("--replace-original") => {
                writeln!(
                    err,
                    "This restore option is unavailable: {}",
                    option.to_string_lossy()
                )?;
                return Ok(4);
            }
            _ => {
                writeln!(err, "Invalid restore option: {}", option.to_string_lossy())?;
                return Ok(2);
            }
        }
    }
    if [editable, original, fallback]
        .into_iter()
        .filter(|selected| *selected)
        .count()
        > 1
    {
        writeln!(
            err,
            "Use only one of --editable, --original-only, or --allow-render-fallback."
        )?;
        return Ok(2);
    }
    let input = Path::new(input);
    let result = if fallback {
        restore::restore_with_render_fallback(input, result_path, overwrite)
    } else if editable {
        restore::restore_edited(input, result_path, overwrite)
    } else if original {
        restore::restore_original(input, result_path, overwrite)
    } else {
        restore::restore_auto(input, result_path, overwrite)
    };
    match result {
        Ok(report) => {
            let rendered = report.fidelity == "F3";
            if as_json {
                writeln!(
                    out,
                    "{}",
                    json!({"output_path": report.output_path.to_string_lossy(),
                    "bytes_written": report.bytes_written, "fidelity": report.fidelity})
                )?;
            } else {
                writeln!(out, "{}", report.output_path.display())?;
                if rendered {
                    writeln!(out, "Fidelity: F3 (new PDF rendered from Markdown).")?;
                }
            }
            Ok(u8::from(rendered))
        }
        Err(error) => {
            writeln!(err, "{error}")?;
            Ok(error.exit_code())
        }
    }
}

fn run_ocr(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let (input, language) = match args {
        [input] if !input.is_empty() && !is_option(input) => (input, "eng"),
        [input, marker, language]
            if !input.is_empty() && !is_option(input) && marker == "--language" =>
        {
            (input, language.to_str().unwrap_or(""))
        }
        _ => {
            writeln!(err, "Usage: ocr IMAGE [--language LANGUAGE]")?;
            return Ok(2);
        }
    };
    match ocr::recognize_image(Path::new(input), language) {
        Ok(lines) => {
            writeln!(
                out,
                "{}",
                json!({"lines": lines.iter().map(ocr::Line::json).collect::<Vec<_>>() })
            )?;
            Ok(0)
        }
        Err(error) => {
            writeln!(err, "{error}")?;
            Ok(error.exit_code())
        }
    }
}

fn is_option(value: &OsStr) -> bool {
    value.as_encoded_bytes().first() == Some(&b'-') && value != "-"
}
