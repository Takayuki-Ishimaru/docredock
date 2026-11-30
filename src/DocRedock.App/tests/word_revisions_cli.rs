use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;
use zip::{ZipWriter, write::SimpleFileOptions};

const WORD_NAMESPACE: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

fn source(directory: &TempDir, body: &str, extra: &[(&str, &str)]) -> PathBuf {
    let path = directory.path().join("source.docx");
    let mut writer = ZipWriter::new(fs::File::create(&path).unwrap());
    let document =
        format!(r#"<w:document xmlns:w="{WORD_NAMESPACE}"><w:body>{body}</w:body></w:document>"#);
    let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    for (name, content) in [
        ("[Content_Types].xml", types),
        ("word/document.xml", document.as_str()),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    {
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    path
}

fn export(source: &Path, output: &Path, options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
        .arg("export")
        .arg(source)
        .arg("--output")
        .arg(output)
        .args(["--ocr", "off", "--json"])
        .args(options)
        .output()
        .unwrap()
}

#[test]
fn word_revision_policies_and_hidden_content_are_independent() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(
        &directory,
        r#"
        <w:p><w:r><w:t xml:space="preserve">Before </w:t></w:r>
        <w:del><w:r><w:delText>Old text</w:delText></w:r></w:del>
        <w:ins><w:r><w:rPr><w:b/></w:rPr><w:t>New text</w:t></w:r></w:ins>
        <w:ins><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden text</w:t></w:r></w:ins>
        <w:r><w:t>&lt;ins&gt;literal&lt;/ins&gt;</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:moveFrom><w:r><w:delText>Old cell</w:delText></w:r></w:moveFrom>
        <w:moveTo><w:r><w:t>New cell</w:t></w:r></w:moveTo></w:p></w:tc></w:tr></w:tbl>
    "#,
        &[],
    );
    let original = fs::read(&source).unwrap();

    let markup_path = directory.path().join("markup.md");
    let markup = export(&source, &markup_path, &["--fail-on-review"]);
    assert_eq!(markup.status.code(), Some(11), "{markup:?}");
    let markup_json: Value = serde_json::from_slice(&markup.stdout).unwrap();
    assert_eq!(markup_json["results"][0]["review_required"], true);
    assert!(
        markup_json["results"][0]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| {
                diagnostic["code"] == "DeletedRevisionContentIncluded"
                    && diagnostic["severity"] == "warning"
            })
    );
    let markdown = fs::read_to_string(&markup_path).unwrap();
    assert!(
        markdown.contains("<del>Old text</del><ins>**New text**</ins>"),
        "{markdown}"
    );
    assert!(
        markdown.contains("<del>Old cell</del><ins>New cell</ins>"),
        "{markdown}"
    );
    assert!(
        markdown.contains("&lt;ins&gt;literal&lt;/ins&gt;"),
        "{markdown}"
    );
    assert!(!markdown.contains("Hidden text"));

    let html_path = directory.path().join("markup.html");
    let html = export(
        &source,
        &html_path,
        &["--office-layout", "structured", "--revisions", "markup"],
    );
    assert!(matches!(html.status.code(), Some(0 | 1)), "{html:?}");
    let html = fs::read_to_string(html_path).unwrap();
    assert!(html.contains("<del>Old text</del><ins><strong>New text</strong></ins>"));
    assert!(html.contains("&lt;ins&gt;literal&lt;/ins&gt;"));
    assert!(!html.contains("Hidden text"));

    let final_path = directory.path().join("final.md");
    let finalized = export(
        &source,
        &final_path,
        &["--revisions", "final", "--fail-on-review"],
    );
    assert!(finalized.status.success(), "{finalized:?}");
    let final_report: Value = serde_json::from_slice(&finalized.stdout).unwrap();
    let final_row = &final_report["results"][0];
    assert_eq!(final_row["review_required"], false);
    assert_eq!(final_row["warning_count"], 0);
    assert!(
        final_row["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| {
                diagnostic["code"] == "TrackedRevisionsPresent"
                    && diagnostic["severity"] == "information"
            })
    );
    let markdown = fs::read_to_string(final_path).unwrap();
    assert!(markdown.contains("New text") && markdown.contains("New cell"));
    assert!(
        !markdown.contains("Old text")
            && !markdown.contains("Old cell")
            && !markdown.contains("Hidden text")
    );
    assert!(!markdown.contains("<ins>") && !markdown.contains("<del>"));

    let complete_path = directory.path().join("complete.md");
    let complete = export(
        &source,
        &complete_path,
        &["--content-policy", "complete", "--revisions", "final"],
    );
    assert!(
        matches!(complete.status.code(), Some(0 | 1)),
        "{complete:?}"
    );
    let markdown = fs::read_to_string(complete_path).unwrap();
    assert!(markdown.contains("Hidden text") && !markdown.contains("Old text"));

    let rejected_path = directory.path().join("rejected.md");
    let reject = export(&source, &rejected_path, &["--revisions", "reject"]);
    assert_eq!(reject.status.code(), Some(7), "{reject:?}");
    assert!(!rejected_path.exists());
    let refused = export(
        &source,
        &rejected_path,
        &["--revisions", "markup", "--content-policy", "sanitized"],
    );
    assert_eq!(refused.status.code(), Some(7), "{refused:?}");
    assert!(!rejected_path.exists());
    fs::write(&rejected_path, "existing output\n").unwrap();
    let reject_overwrite = export(
        &source,
        &rejected_path,
        &["--revisions", "reject", "--force"],
    );
    assert_eq!(
        reject_overwrite.status.code(),
        Some(7),
        "{reject_overwrite:?}"
    );
    assert_eq!(
        fs::read_to_string(&rejected_path).unwrap(),
        "existing output\n"
    );

    let sanitized_default_path = directory.path().join("sanitized-default.md");
    let sanitized_default = export(
        &source,
        &sanitized_default_path,
        &["--content-policy", "sanitized", "--fail-on-review"],
    );
    assert!(sanitized_default.status.success(), "{sanitized_default:?}");
    let markdown = fs::read_to_string(sanitized_default_path).unwrap();
    assert!(markdown.contains("New text"));
    assert!(!markdown.contains("Old text") && !markdown.contains("Hidden text"));

    let sanitized_path = directory.path().join("sanitized.md");
    let sanitized = export(
        &source,
        &sanitized_path,
        &[
            "--revisions",
            "markup",
            "--content-policy",
            "sanitized",
            "--allow-revision-sharing",
            "--fail-on-review",
        ],
    );
    assert_eq!(sanitized.status.code(), Some(11), "{sanitized:?}");
    let markdown = fs::read_to_string(sanitized_path).unwrap();
    assert!(markdown.contains("<del>Old text</del>"));
    assert!(!markdown.contains("Hidden text"));
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn word_sharing_gate_covers_auxiliary_parts_and_package_body() {
    let directory = tempfile::tempdir().unwrap();
    let notes = format!(
        r#"
        <w:footnotes xmlns:w="{WORD_NAMESPACE}"><w:footnote w:id="1"><w:p>
        <w:del><w:r><w:delText>Retired note</w:delText></w:r></w:del>
        <w:ins><w:r><w:t>Active note</w:t></w:r></w:ins>
        </w:p></w:footnote></w:footnotes>
    "#
    );
    let path = source(
        &directory,
        "<w:p><w:r><w:t>Body</w:t></w:r></w:p>",
        &[("word/footnotes.xml", &notes)],
    );
    let rejected_path = directory.path().join("rejected.md");
    let reject = export(&path, &rejected_path, &["--revisions", "reject"]);
    assert_eq!(reject.status.code(), Some(7), "{reject:?}");
    assert!(!rejected_path.exists());

    let package_path = directory.path().join("review.zip");
    let packaged = export(
        &path,
        &package_path,
        &["--ai-package", "zip", "--revisions", "markup"],
    );
    assert!(
        matches!(packaged.status.code(), Some(0 | 1)),
        "{packaged:?}"
    );
    let package = docredock_rust::ai_package_read::review(&package_path).unwrap();
    assert_eq!(package["revision_sharing"]["required"], true);
    assert_eq!(
        package["revision_sharing"]["details"]["deleted_text_included"],
        true
    );
    let part =
        docredock_rust::ai_package_read::read(&package_path, "part-0001", false, None).unwrap();
    assert_eq!(part["status"], "review-required");
    assert!(part.get("markdown").is_none());
}

#[test]
fn retained_cells_with_different_final_columns_are_emitted_in_row_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = source(
        &directory,
        r#"<w:tbl>
        <w:tr><w:tc><w:tcPr><w:cellDel/></w:tcPr><w:p><w:r><w:t>Deleted left</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Header right</w:t></w:r></w:p></w:tc></w:tr>
        <w:tr><w:tc><w:p><w:r><w:t>Retained left</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:cellDel/></w:tcPr><w:p><w:r><w:t>Deleted right</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#,
        &[],
    );
    let output_path = directory.path().join("cells.md");
    let result = export(&path, &output_path, &["--revisions", "final"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        report["results"][0]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| { diagnostic["code"] == "DocxFinalTableGridUnresolved" })
    );
    let text = fs::read_to_string(output_path).unwrap();
    assert!(text.find("Header right").unwrap() < text.find("Retained left").unwrap());
    assert!(!text.contains("Deleted") && !text.lines().any(|line| line.starts_with('|')));
}
