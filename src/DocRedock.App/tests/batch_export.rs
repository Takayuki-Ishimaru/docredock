use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures")
        .join(name)
}

#[test]
fn document_format_probe_classifies_by_content_and_rejects_broken_archives() {
    use docredock_rust::{detect_format, Error, Format};
    use std::io::Write;

    let directory = tempfile::tempdir().unwrap();
    for (part, has_types, format) in [
        ("word/document.xml", true, Some(Format::Docx)),
        ("xl/workbook.xml", true, Some(Format::Xlsx)),
        ("ppt/presentation.xml", true, Some(Format::Pptx)),
        ("word/document.xml", false, None),
        ("misc.xml", true, None),
    ] {
        let path = directory.path().join("payload.bin");
        let file = fs::File::create(&path).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file(part, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(b"<document/>").unwrap();
        if has_types {
            archive
                .start_file(
                    "[Content_Types].xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            archive.write_all(b"<Types/>").unwrap();
        }
        drop(archive.finish().unwrap());
        assert_eq!(detect_format(&path).unwrap(), format);
    }
    let path = directory.path().join("unexpected.docx");
    fs::write(&path, b"%PDF-1.7\n").unwrap();
    assert_eq!(detect_format(&path).unwrap(), Some(Format::Pdf));
    fs::write(&path, b"ordinary text").unwrap();
    assert_eq!(detect_format(&path).unwrap(), None);
    fs::write(&path, b"PK\x03\x04").unwrap();
    assert!(matches!(
        detect_format(&path),
        Err(Error::InvalidDocument(_))
    ));
}

#[test]
fn ai_package_size_estimate_matches_the_exported_markdown() {
    use docredock_rust::{
        ai_package::{self, ProjectionOptions},
        cancellation::{was_cancelled, Token},
        ContentPolicy, Format, ReadOptions,
    };

    let directory = tempfile::tempdir().unwrap();
    let workbook = fixture("Evaluation/V030/workbook_base.xlsx");
    let options = || ProjectionOptions {
        sheets: &[],
        target_chars: 128,
        table_row_blocks: true,
        token_estimate_multiplier: 1.0,
        sanitized: false,
        ocr: None,
        folder: true,
    };
    let read = ReadOptions {
        content_policy: ContentPolicy::Complete,
        ..ReadOptions::default()
    };
    let cancelled = Token::default();
    cancelled.cancel();
    let result =
        cancelled.run(|| ai_package::preview_with_read_options(&workbook, false, options(), read));
    assert!(was_cancelled(&result.unwrap_err()));

    let estimate =
        ai_package::preview_with_read_options(&workbook, false, options(), read).unwrap();
    assert_eq!(estimate.format, Format::Xlsx);
    assert_eq!(estimate.target_characters, 128);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);

    let destination = directory.path().join("package");
    let exported = ai_package::export_with_read_options(
        &workbook,
        &destination,
        false,
        false,
        options(),
        read,
    )
    .unwrap();
    assert_eq!(exported.size, estimate);
    let document = fs::read_to_string(destination.join("document.md")).unwrap();
    let lengths: Vec<_> = fs::read_dir(destination.join("parts"))
        .unwrap()
        .map(|part| {
            fs::read_to_string(part.unwrap().path())
                .unwrap()
                .encode_utf16()
                .count()
        })
        .collect();
    assert!(!lengths.is_empty());
    assert_eq!(
        estimate.document_characters,
        document.encode_utf16().count()
    );
    assert_eq!(estimate.part_count, lengths.len());
    assert_eq!(
        estimate.total_part_characters,
        lengths.iter().sum::<usize>()
    );
    assert_eq!(
        estimate.maximum_part_characters,
        *lengths.iter().max().unwrap()
    );
    assert_eq!(
        estimate.exceeding_parts,
        lengths.iter().filter(|&&length| length > 128).count(),
    );
}

#[test]
fn fail_on_review_marks_a_written_package_without_changing_plain_exports() {
    let dir = tempfile::tempdir().unwrap();
    let workbook = fixture("Evaluation/V030/workbook_base.xlsx");
    let package = dir.path().join("review.zip");
    let command = cli()
        .arg("export")
        .arg(&workbook)
        .args(["--ai-package", "zip", "--output"])
        .arg(&package)
        .args(["--json", "--fail-on-review"])
        .output()
        .unwrap();
    assert_eq!(command.status.code(), Some(11), "{command:?}");
    let result: Value = serde_json::from_slice(&command.stdout).unwrap();
    assert_eq!(result["exit_code"], 11);
    assert_eq!(result["results"][0]["exit_code"], 11);
    assert_eq!(result["results"][0]["review_required"], true);
    assert_eq!(result["results"][0]["output"], package.to_str().unwrap());
    assert!(docredock_rust::ai_package_read::review(&package).is_ok());
    let plain = cli()
        .arg("export")
        .arg(&workbook)
        .args(["--output", "-", "--fail-on-review"])
        .output()
        .unwrap();
    assert!(plain.status.success(), "{plain:?}");
    assert!(!plain.stdout.is_empty());

    let missing = dir.path().join("missing.xlsx");
    for inputs in [[&workbook, &missing], [&missing, &workbook]] {
        let output_dir = tempfile::tempdir_in(dir.path()).unwrap();
        let command = cli()
            .arg("export")
            .args(inputs)
            .args(["--ai-package", "zip", "--output-dir"])
            .arg(output_dir.path())
            .args(["--json", "--fail-on-review"])
            .output()
            .unwrap();
        assert_eq!(command.status.code(), Some(2), "{command:?}");
        let result: Value = serde_json::from_slice(&command.stdout).unwrap();
        assert_eq!(result["exit_code"], 2);
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row["exit_code"] == 11));
        assert!(rows.iter().any(|row| row["exit_code"] == 2));
    }
}

#[test]
fn ai_package_token_estimate_multiplier_is_applied_once() {
    let dir = tempfile::tempdir().unwrap();
    let workbook = fixture("Evaluation/V030/workbook_base.xlsx");
    let run = |path: &Path, options: &[&str]| {
        cli()
            .arg("export")
            .arg(&workbook)
            .arg("--output")
            .arg(path)
            .args(options)
            .output()
            .unwrap()
    };
    let baseline = dir.path().join("baseline");
    let widened = dir.path().join("widened");
    let default_export = run(&baseline, &["--ai-package", "dir"]);
    assert!(default_export.status.success(), "{default_export:?}");
    let margin = run(
        &widened,
        &[
            "--ai-package",
            "dir",
            "--token-estimate-multiplier",
            " 2.5 ",
        ],
    );
    assert!(margin.status.success(), "{margin:?}");
    let read =
        |path: &Path| docredock_rust::ai_package_read::read(path, "part-0001", true, None).unwrap();
    let original = read(&baseline);
    let adjusted = read(&widened);
    assert_eq!(original["token_estimate_multiplier"], 1.0);
    assert_eq!(adjusted["token_estimate_multiplier"], 2.5);
    assert_eq!(original["markdown"], adjusted["markdown"]);
    let expected = (original["estimated_tokens"].as_f64().unwrap() * 2.5).ceil() as i64;
    assert_eq!(adjusted["estimated_tokens"], expected);
    let rejected = dir.path().join("invalid");
    for invalid in ["0.5", "101", "NaN", "foo"] {
        assert_eq!(
            run(
                &rejected,
                &[
                    "--ai-package",
                    "dir",
                    "--token-estimate-multiplier",
                    invalid
                ]
            )
            .status
            .code(),
            Some(2)
        );
    }
    assert_eq!(
        run(&rejected, &["--token-estimate-multiplier", "2.5"])
            .status
            .code(),
        Some(2)
    );
    assert!(!rejected.exists());
}

#[test]
fn doctor_reports_capabilities_and_agrees_on_strict_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let doctor = |options: &[&str]| {
        cli()
            .current_dir(dir.path())
            .env("DOCREDOCK_OCR_MODELS", dir.path().join("missing"))
            .arg("doctor")
            .args(options)
            .output()
            .unwrap()
    };
    let normal = doctor(&["--json"]);
    assert!(normal.status.success(), "{normal:?}");
    let json: Value = serde_json::from_slice(&normal.stdout).unwrap();
    assert_eq!(json["schema_version"], "1");
    assert_eq!(json["summary"]["required_ready"], true);
    let capabilities = json["capabilities"].as_array().unwrap();
    assert!(capabilities.iter().any(|item| {
        item["id"] == "pdf-rasterizer" && item["status"] == "ready" && item["provider"] == "hayro"
    }));
    assert!(capabilities
        .iter()
        .any(|item| { item["id"] == "ocr-native" && item["status"] == "unavailable" }));
    let strict = doctor(&["--json", "--strict"]);
    assert_eq!(strict.status.code(), Some(1));
    let json: Value = serde_json::from_slice(&strict.stdout).unwrap();
    assert_eq!(json["exit_code"], 1);
    let text = doctor(&["--strict"]);
    assert_eq!(text.status.code(), strict.status.code());
    assert!(String::from_utf8_lossy(&text.stdout).contains("Exit code: 1"));
    assert_eq!(doctor(&["file.pdf"]).status.code(), Some(2));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn licenses_lists_packaged_data_and_verifies_only_in_a_source_checkout() {
    let temporary = tempfile::tempdir().unwrap();
    let run = |cwd: &Path, verify| {
        let mut command = cli();
        command.current_dir(cwd).args(["licenses", "--json"]);
        if verify {
            command.arg("--verify");
        }
        command.output().unwrap()
    };
    let bundled = run(temporary.path(), false);
    assert!(bundled.status.success(), "{bundled:?}");
    let json: Value = serde_json::from_slice(&bundled.stdout).unwrap();
    assert!(json["packages"].as_array().unwrap().is_empty());
    assert!(!json["sourceData"].as_array().unwrap().is_empty());
    assert_eq!(run(temporary.path(), true).status.code(), Some(9));

    let source = temporary.path().join("source");
    fs::create_dir_all(source.join("licenses")).unwrap();
    fs::create_dir_all(source.join("src/DocRedock.App")).unwrap();
    fs::write(source.join("src/DocRedock.App/Cargo.toml"), []).unwrap();
    fs::write(source.join("licenses/allowlist.json"),
        br#"{"allowedLicenses":["MIT"],"packages":[],"sourceData":[{"id":"Fixture","version":"1","license":"MIT","source":"https://example.com/data"}]}"#,
    ).unwrap();
    let checked = run(&source.join("src"), true);
    assert!(checked.status.success(), "{checked:?}");
    let text = cli()
        .current_dir(&source)
        .args(["licenses", "--verify"])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    assert!(String::from_utf8_lossy(&text.stdout)
        .contains("Bundled source-data license verification: passed"));
    fs::write(
        source.join("licenses/allowlist.json"),
        br#"{"allowedLicenses":["MIT"],"packages":[],"sourceData":[{"id":"Fixture","version":"1","license":"OFL-1.1","source":"https://example.com/data"}]}"#,
    )
    .unwrap();
    let checked = run(&source, true);
    assert_eq!(checked.status.code(), Some(9), "{checked:?}");
    assert!(String::from_utf8_lossy(&checked.stderr).contains("LIC006"));
}

#[test]
fn writes_a_verified_ai_package_directory_without_replacing_existing_contents() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture("Evaluation/V030/workbook_base.xlsx");
    let export = || {
        let mut command = cli();
        command
            .arg("export")
            .arg(&source)
            .args([
                "--ai-package",
                "dir",
                "--sheets",
                "Summary",
                "--table-row-blocks",
                "--content-policy",
                "sanitized",
                "--revisions",
                "final",
                "--visual-inference",
                "native-only",
            ])
            .arg("--output-dir")
            .arg(dir.path());
        command
    };
    let output = export().output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let package = dir.path().join("workbook_base-package");
    let manifest = package.join("manifest.json");
    let original = fs::read(&manifest).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&original).unwrap()["content_policy"],
        "sanitized"
    );
    let review = cli()
        .args(["package", "review"])
        .arg(&package)
        .arg("--json")
        .output()
        .unwrap();
    assert!(review.status.success(), "{review:?}");

    let sentinel = package.join("user.txt");
    fs::write(&sentinel, "keep").unwrap();
    let refused = export().arg("--force").output().unwrap();
    assert!(!refused.status.success());
    assert_eq!(fs::read(&manifest).unwrap(), original);
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}

#[test]
fn batch_preflights_names_and_can_qualify_names_by_input_extension() {
    let dir = tempfile::tempdir().unwrap();
    fs::copy(
        fixture("Evaluation/V030/image_nospace.docx"),
        dir.path().join("Report.DOCX"),
    )
    .unwrap();
    fs::copy(
        fixture("Evaluation/V030/workbook_base.xlsx"),
        dir.path().join("Report.xlsx"),
    )
    .unwrap();
    fs::write(dir.path().join("~$Report.xlsx"), "office lock").unwrap();
    fs::write(dir.path().join("hidden.pdf"), "not selected").unwrap();
    let target = dir.path().join("out");
    let blocked = cli()
        .arg("export")
        .arg(dir.path())
        .arg("--output-dir")
        .arg(&target)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!blocked.status.success() && !target.exists(), "{blocked:?}");
    let denied: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(denied["schema"], "docredock.export.v2");
    let denied = denied["results"].as_array().unwrap();
    assert_eq!(denied.len(), 2);
    assert!(denied
        .iter()
        .all(|row| row["output"].is_null() && row["attention"] == serde_json::json!(["failed"])));
    let result = cli()
        .arg("export")
        .arg(dir.path())
        .arg("--output-dir")
        .arg(&target)
        .args(["--keep-source-extension", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["schema"], "docredock.export.v2");
    assert_eq!(result["results"][0]["output_format"], "markdown");
    assert_eq!(result["results"][0]["needs_attention"], false);
    assert_eq!(result["results"].as_array().unwrap().len(), 2);
    assert!(target.join("Report.DOCX.md").is_file());
    assert!(target.join("Report.xlsx.md").is_file());
}

#[test]
fn sanitized_exports_distinguish_automatic_and_forced_ocr() {
    let directory = tempfile::tempdir().unwrap();
    let pdf = fixture("Evaluation/V030/onecol.pdf");
    let export = |ocr| {
        let mut command = cli();
        command
            .arg("export")
            .arg(&pdf)
            .args([
                "--allow-pdf",
                "--content-policy",
                "sanitized",
                "--ocr",
                ocr,
                "--json",
            ])
            .arg("--output-dir")
            .arg(directory.path());
        command.output().unwrap()
    };
    let forced = export("on");
    assert_eq!(forced.status.code(), Some(2), "{forced:?}");
    assert!(String::from_utf8_lossy(&forced.stderr).contains("excludes OCR-derived text"));
    assert!(!directory.path().join("onecol.md").exists());
    let auto = export("auto");
    assert!(auto.status.success(), "{auto:?}");
    let data: Value = serde_json::from_slice(&auto.stdout).unwrap();
    assert_eq!(data["results"][0]["review_required"], false);
    assert!(fs::read_to_string(directory.path().join("onecol.md"))
        .unwrap()
        .contains("Revenue policy."));

    let direct = docredock_rust::ai_package::export_with_projection_options(
        &pdf,
        &directory.path().join("no.zip"),
        true,
        false,
        docredock_rust::ai_package::ProjectionOptions {
            sheets: &[],
            target_chars: 12_000,
            table_row_blocks: false,
            token_estimate_multiplier: 1.0,
            sanitized: true,
            ocr: Some(("eng", true)),
            folder: false,
        },
    );
    assert!(direct
        .unwrap_err()
        .to_string()
        .contains("excludes OCR-derived text"));
    assert!(!directory.path().join("no.zip").exists());
}

#[test]
fn a_missing_input_does_not_block_another_batch_input() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.docx");
    let source = fixture("Evaluation/V030/image_nospace.docx");
    let output = cli()
        .arg("export")
        .arg(&missing)
        .arg(&source)
        .arg("--output-dir")
        .arg(directory.path())
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["exit_code"], 2);
    assert_eq!(
        report["results"][0]["input"],
        missing.to_string_lossy().as_ref()
    );
    assert_eq!(report["results"][0]["error"]["code"], "invalid_input");
    assert_eq!(report["results"][1]["exit_code"], 0);
    let markdown = directory.path().join("image_nospace.md");
    assert_eq!(
        report["results"][1]["output"],
        markdown.to_string_lossy().as_ref()
    );
    assert!(fs::read_to_string(markdown)
        .unwrap()
        .contains("Editable OLD"));
}

#[test]
fn explicit_output_accepts_stdout_and_refuses_an_input_alias() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("sample.docx");
    let original = fs::read(fixture("Evaluation/V030/image_nospace.docx")).unwrap();
    fs::write(&source, &original).unwrap();
    let linked = dir.path().join("linked.md");
    fs::hard_link(&source, &linked).unwrap();
    let denied = cli()
        .arg("export")
        .arg(&source)
        .arg("-o")
        .arg(&linked)
        .arg("--force")
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert_eq!(fs::read(&linked).unwrap(), original);
    let output = cli()
        .arg("export")
        .arg(&source)
        .args(["-o", "-"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .contains("Editable OLD"));
    assert!(!dir.path().join("sample.md").exists());
    let html = dir.path().join("named.HTM");
    let output = cli()
        .arg("export")
        .arg(&source)
        .arg("-o")
        .arg(&html)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(fs::read_to_string(html)
        .unwrap()
        .starts_with("<!doctype html>"));
    let alias = cli()
        .arg("export")
        .arg(&source)
        .args(["--format", "MD", "-o", "-"])
        .output()
        .unwrap();
    assert!(alias.status.success(), "{alias:?}");
    assert!(String::from_utf8(alias.stdout)
        .unwrap()
        .contains("Editable OLD"));
    let invalid = cli()
        .arg("export")
        .arg(&source)
        .args(["--json", "--nonexistent"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let invalid: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(invalid["schema"], "docredock.export.v2");
    assert_eq!(invalid["results"], serde_json::json!([]));
    assert_eq!(invalid["error"]["code"], "invalid_input");
}

#[test]
fn roundtrip_export_preflight_and_restore_work_through_the_native_cli() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture("Evaluation/V030/image_nospace.docx");
    let markdown = dir.path().join("native.md");
    let result = cli()
        .arg("export")
        .arg(&source)
        .args(["--profile", "roundtrip", "--sidecar", "zip", "-o"])
        .arg(&markdown)
        .arg("--json")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["export"]["profile"], "roundtrip");
    assert_eq!(result["results"][0]["mode"], "roundtrip");
    assert_eq!(
        result["results"][0]["sidecar"],
        markdown.with_extension("drmd").to_string_lossy().as_ref()
    );
    assert!(markdown.with_extension("drmd").is_file());

    let check = cli()
        .arg("preflight")
        .arg(&markdown)
        .arg("--json")
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&check.stdout).unwrap()["can_restore"],
        true
    );
    assert!(!dir.path().join("native-restored.docx").exists());
    let restored = dir.path().join("restored.docx");
    let result = cli()
        .arg("restore")
        .arg(&markdown)
        .arg("--output")
        .arg(&restored)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(restored).unwrap(), fs::read(source).unwrap());
}

#[test]
fn source_cli_matches_the_native_mcp_inventory_model() {
    let source = fixture("Evaluation/V030/image_nospace.docx");
    let result = cli()
        .arg("source")
        .arg(&source)
        .arg("--json")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["kind"], "inventory");
    assert!(result["parts"]
        .as_array()
        .unwrap()
        .contains(&Value::from("word/document.xml")));
}
