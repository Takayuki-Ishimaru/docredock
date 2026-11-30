use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Barrier},
};

use docredock_rust::{
    restore::{restore_edited, restore_original},
    roundtrip_export::{export_roundtrip, export_roundtrip_to, Profile, SidecarForm},
    Error, Format,
};
use serde_json::Value;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures")
        .join(name)
}

fn fixture_word(dir: &Path) -> PathBuf {
    let path = dir.join("original.docx");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for (name, data) in [
        ("word/document.xml", concat!(
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>",
            "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>日本😀 Word original</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>Remove this</w:t></w:r></w:p>",
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Existing table</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
            "<w:sectPr/></w:body></w:document>",
        )),
        ("_rels/.rels", concat!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" ",
            "Target=\"word/document.xml\"/></Relationships>",
        )),
        ("opaque.bin", "Unknown package member"),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    path
}

fn member(path: &Path, name: &str) -> String {
    if path.is_dir() {
        return fs::read_to_string(path.join(name)).unwrap();
    }
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut output = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    output
}

#[test]
fn diff_reports_verified_edits_and_rebase_preserves_the_previous_workspace() {
    let temporary = tempfile::tempdir().unwrap();
    let original = fixture_word(temporary.path());
    let baseline = temporary.path().join("baseline.md");
    let sidecar = baseline.with_extension("drmd");
    export_roundtrip_to(
        &original,
        &baseline,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Directory,
    )
    .unwrap();
    let cli = || Command::new(env!("CARGO_BIN_EXE_docredock-rust"));
    let diff = || {
        cli()
            .arg("diff")
            .arg(&baseline)
            .arg("--json")
            .output()
            .unwrap()
    };
    let unchanged = diff();
    assert!(unchanged.status.success(), "{unchanged:?}");
    let report: Value = serde_json::from_slice(&unchanged.stdout).unwrap();
    assert_eq!(
        report["patch_set"]["operations"].as_array().unwrap().len(),
        0
    );

    let baseline_markdown = fs::read_to_string(&baseline).unwrap();
    let changed = baseline_markdown.replace("Word original", "Word revised");
    assert_ne!(changed, baseline_markdown);
    fs::write(&baseline, &changed).unwrap();
    let edited = diff();
    assert!(edited.status.success(), "{edited:?}");
    let report: Value = serde_json::from_slice(&edited.stdout).unwrap();
    let operation = &report["patch_set"]["operations"][0];
    assert_eq!(operation["kind"], "replace_content");
    assert_eq!(
        operation["before"]["content"]["text"],
        "日本😀 Word original"
    );
    assert_eq!(operation["after"]["content"]["text"], "日本😀 Word revised");
    assert_eq!(
        report["dirty_set"]["dirty_part_uris"][0],
        "/word/document.xml"
    );

    let manifest = member(&sidecar, "manifest.json");
    let document: Value = serde_json::from_str(&manifest).unwrap();
    let next_source = fixture("Evaluation/V030/image_nospace.docx");
    let rebase = || {
        let mut command = cli();
        command
            .arg("rebase")
            .arg(&baseline)
            .arg("--source")
            .arg(&next_source);
        command
    };
    let overlap = rebase().arg("--output").arg(&baseline).output().unwrap();
    assert!(!overlap.status.success());
    let inside = rebase()
        .arg("--output")
        .arg(sidecar.join("inside.md"))
        .output()
        .unwrap();
    assert!(!inside.status.success());
    let rebased = rebase().arg("--json").output().unwrap();
    assert!(rebased.status.success(), "{rebased:?}");
    let next = temporary.path().join("baseline-rebased.md");
    let next_manifest: Value =
        serde_json::from_str(&member(&next.with_extension("drmd"), "manifest.json")).unwrap();
    assert_eq!(next_manifest["document_id"], document["document_id"]);
    assert_ne!(
        next_manifest["source"]["sha256"],
        document["source"]["sha256"]
    );
    assert!(fs::read_to_string(&next).unwrap().contains("Editable OLD"));
    let restored = temporary.path().join("rebased-original.docx");
    restore_original(&next, Some(&restored), false).unwrap();
    assert_eq!(fs::read(restored).unwrap(), fs::read(next_source).unwrap());
    assert_eq!(fs::read_to_string(&baseline).unwrap(), changed);
    assert_eq!(member(&sidecar, "manifest.json"), manifest);
    assert!(!sidecar.join("inside.md").exists());

    fs::write(&baseline, format!("{changed}\nextra unbound text\n")).unwrap();
    let unsupported = diff();
    assert_eq!(unsupported.status.code(), Some(6), "{unsupported:?}");
    fs::write(&baseline, changed).unwrap();
}

#[test]
fn restores_the_original_bytes_for_every_format_and_sidecar_form() {
    let temporary = tempfile::tempdir().unwrap();
    let source_dir = temporary.path().join("inputs");
    fs::create_dir(&source_dir).unwrap();
    let office = fixture_word(&source_dir);
    for (input, format, form, profile) in [
        (
            office,
            Format::Docx,
            SidecarForm::Directory,
            Profile::RoundTrip,
        ),
        (
            fixture("Evaluation/V030/workbook_base.xlsx"),
            Format::Xlsx,
            SidecarForm::Zip,
            Profile::Audit,
        ),
        (
            fixture("Pptx/schedule-shape-grid-gapped.pptx"),
            Format::Pptx,
            SidecarForm::Directory,
            Profile::Audit,
        ),
        (
            fixture("Evaluation/V030/onecol.pdf"),
            Format::Pdf,
            SidecarForm::Zip,
            Profile::RoundTrip,
        ),
    ] {
        let exported =
            export_roundtrip(&input, temporary.path(), true, false, profile, form).unwrap();
        assert_eq!(exported.format, format);
        assert_eq!(
            exported.output_path.with_extension("drmd"),
            exported.sidecar_path
        );
        assert_eq!(
            exported.sidecar_path.is_dir(),
            form == SidecarForm::Directory
        );
        let manifest: Value =
            serde_json::from_str(&member(&exported.sidecar_path, "manifest.json")).unwrap();
        assert_eq!(manifest["projection"]["profile"], profile.as_str());
        if matches!(format, Format::Docx | Format::Pdf) {
            assert_eq!(
                manifest["capabilities"]["editable_restore"],
                format == Format::Docx
            );
        }
        let restored = restore_original(&exported.output_path, None, false).unwrap();
        assert_eq!(
            fs::read(&input).unwrap(),
            fs::read(restored.output_path).unwrap()
        );
    }
}

#[test]
fn renders_from_markdown_and_uses_pdf_fallback_only_when_requested() {
    let temp = tempfile::tempdir().unwrap();
    let markdown = temp.path().join("draft.md");
    fs::write(&markdown, "# Example draft\n\nThe first paragraph.\n").unwrap();
    let cli = || Command::new(env!("CARGO_BIN_EXE_docredock-rust"));
    let rendered = cli()
        .arg("render")
        .arg(&markdown)
        .args(["--format", "docx", "--json"])
        .output()
        .unwrap();
    assert!(rendered.status.success(), "{rendered:?}");
    let report: Value = serde_json::from_slice(&rendered.stdout).unwrap();
    assert_eq!(report["fidelity"], "F3");
    assert!(
        member(&markdown.with_extension("docx"), "word/document.xml")
            .contains("The first paragraph.")
    );

    let source = fixture("Evaluation/V030/onecol.pdf");
    let projection = temp.path().join("projection.md");
    let exported = export_roundtrip_to(
        &source,
        &projection,
        true,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    let original_md = fs::read_to_string(&projection).unwrap();
    let edited = original_md.replace("Revenue policy.", "Revenue amended.");
    assert_ne!(original_md, edited);
    fs::write(&projection, &edited).unwrap();
    let output = temp.path().join("fresh.pdf");
    let restore = || {
        let mut command = cli();
        command
            .arg("restore")
            .arg(&projection)
            .arg("--output")
            .arg(&output);
        command
    };
    let refused = restore().output().unwrap();
    assert!(!refused.status.success());
    assert!(!output.exists());
    let preflight = cli()
        .arg("preflight")
        .arg(&projection)
        .args(["--allow-render-fallback", "--json"])
        .output()
        .unwrap();
    assert!(preflight.status.success(), "{preflight:?}");
    assert!(!output.exists());
    let restored = restore()
        .args(["--allow-render-fallback", "--json"])
        .output()
        .unwrap();
    assert_eq!(restored.status.code(), Some(1), "{restored:?}");
    let report: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(report["fidelity"], "F3");
    let document = docredock_rust::read_document(&output, true).unwrap();
    let text = docredock_rust::render_document_markdown(&document).unwrap();
    assert!(text.contains("Revenue amended."));
    assert_eq!(fs::read_to_string(&projection).unwrap(), edited);
    assert_eq!(
        member(&exported.sidecar_path, "graph/index.json").contains("Revenue amended."),
        false
    );
}

#[test]
fn accepts_both_text_and_structure_edits_from_a_new_word_sidecar() {
    let temporary = tempfile::tempdir().unwrap();
    let source = fixture_word(temporary.path());
    let output = temporary.path().join("custom-source.docx.md");
    let exported = export_roundtrip_to(
        &source,
        &output,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    assert!(exported.editable);
    let baseline = fs::read_to_string(&output).unwrap();
    let replacement = baseline.replace("Word original", "updated");
    fs::write(&output, replacement).unwrap();
    let altered = temporary.path().join("text.docx");
    restore_edited(&output, Some(&altered), false).unwrap();
    assert!(member(&altered, "word/document.xml").contains("<w:b/></w:rPr><w:t>日本😀 updated"));
    assert_eq!(member(&altered, "opaque.bin"), "Unknown package member");

    let deletion = baseline
        .lines()
        .find(|line| line.contains("id=n_0001_00000002"))
        .unwrap();
    let between = baseline.replacen(
        deletion,
        &format!("<!--drmd:new kind=paragraph-->\nInsert first\n\n<!--drmd:new kind=paragraph-->\nInsert second &amp; more\n\n{deletion}"),
        1,
    );
    fs::write(&output, &between).unwrap();
    let inserted = temporary.path().join("inserted.docx");
    restore_edited(&output, Some(&inserted), false).unwrap();
    let xml = member(&inserted, "word/document.xml");
    let first = xml.find("Insert first").unwrap();
    let second = xml.find("Insert second &amp; more").unwrap();
    let original = xml.find("Remove this").unwrap();
    assert!(first < second && second < original);
    assert_eq!(member(&inserted, "opaque.bin"), "Unknown package member");
    fs::write(&output, between.replace("Remove this", "Moved anchor")).unwrap();
    let refused = temporary.path().join("changed-anchor.docx");
    assert!(restore_edited(&output, Some(&refused), false).is_err());
    assert!(!refused.exists());

    let structural = baseline
        .replace(
            &format!("{deletion}\nRemove this\n\n"),
            "<!--drmd:delete id=n_0001_00000002-->\n",
        )
        .replace(
            "<!--drmd:partition-end",
            "<!--drmd:new kind=paragraph-->\nAppend this too\n\n<!--drmd:partition-end",
        );
    fs::write(&output, structural).unwrap();
    let altered = temporary.path().join("structure.docx");
    restore_edited(&output, Some(&altered), false).unwrap();
    let xml = member(&altered, "word/document.xml");
    assert!(!xml.contains("Remove this"));
    assert!(xml.contains("<w:t>Existing table</w:t>"));
    let document = roxmltree::Document::parse(&xml).unwrap();
    let body = document
        .root_element()
        .children()
        .find(|node| node.has_tag_name("body"))
        .unwrap();
    let mut parts = body.children().filter(roxmltree::Node::is_element).rev();
    assert!(parts.next().unwrap().has_tag_name("sectPr"));
    let added = parts.next().unwrap();
    assert!(added.has_tag_name("p"));
    assert!(added
        .descendants()
        .any(|node| node.has_tag_name("t") && node.text() == Some("Append this too")));
    assert_eq!(
        member(&altered, "_rels/.rels"),
        member(&source, "_rels/.rels")
    );
}

#[test]
fn edits_proven_powerpoint_text_and_preserves_the_other_package_parts() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("slide.pptx");
    let mut zip = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    for (name, content) in [
        ("ppt/presentation.xml", concat!(
            "<p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" ",
            "xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">",
            "<p:sldIdLst><p:sldId id=\"256\" r:id=\"rId1\"/></p:sldIdLst></p:presentation>",
        )),
        ("ppt/_rels/presentation.xml.rels", concat!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" ",
            "Target=\"slides/slide4.xml\"/></Relationships>",
        )),
        ("ppt/slides/slide4.xml", concat!(
            "<p:sld xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" ",
            "xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><p:cSld><p:spTree>",
            "<p:sp><p:nvSpPr><p:cNvPr id=\"1\"/></p:nvSpPr><p:txBody>",
            "<a:p><a:r><a:rPr b=\"1\"/><a:t>Visible old</a:t></a:r></a:p></p:txBody></p:sp>",
            "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" hidden=\"1\"/></p:nvSpPr><p:txBody>",
            "<a:p><a:r><a:t>Hidden text</a:t></a:r></a:p></p:txBody></p:sp>",
            "</p:spTree></p:cSld></p:sld>",
        )),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let result = export_roundtrip(
        &source,
        temporary.path(),
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Directory,
    )
    .unwrap();
    assert!(result.editable);
    let markdown = fs::read_to_string(&result.output_path).unwrap();
    assert!(markdown.contains("kind=shape") && !markdown.contains("Hidden text"));
    fs::write(
        &result.output_path,
        markdown.replace("Visible old", "Visible new"),
    )
    .unwrap();
    let restored = restore_edited(&result.output_path, None, false).unwrap();
    assert!(member(&restored.output_path, "ppt/slides/slide4.xml")
        .contains("<a:rPr b=\"1\"/><a:t>Visible new"));
    assert_eq!(
        member(&restored.output_path, "ppt/presentation.xml"),
        member(&source, "ppt/presentation.xml")
    );
}

#[test]
fn edits_existing_worksheet_values_and_formula_from_a_native_sidecar() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("workbook.xlsx");
    let mut zip = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    for (name, content) in [
        ("_rels/.rels", concat!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" ",
            "Target=\"xl/workbook.xml\"/></Relationships>",
        )),
        ("xl/workbook.xml", concat!(
            "<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" ",
            "xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">",
            "<sheets><sheet name=\"Data\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
        )),
        ("xl/_rels/workbook.xml.rels", concat!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" ",
            "Target=\"worksheets/sheet1.xml\"/></Relationships>",
        )),
        ("xl/worksheets/sheet1.xml", concat!(
            "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
            "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>Item</t></is></c></row>",
            "<row r=\"2\" hidden=\"1\"><c r=\"A2\" t=\"inlineStr\"><is><t>Hidden cell</t></is></c></row>",
            "<row r=\"3\"><c r=\"A3\" t=\"inlineStr\"><is><t>Previous</t></is></c>",
            "<c r=\"B3\"><v>2</v></c><c r=\"C3\"><f>B3*2</f><v>4</v></c></row>",
            "</sheetData></worksheet>",
        )),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let exported = export_roundtrip(
        &source,
        temporary.path(),
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    assert!(exported.editable);
    let baseline = fs::read_to_string(&exported.output_path).unwrap();
    assert!(baseline.contains("source-rows=1,3") && !baseline.contains("Hidden cell"));
    let line = baseline
        .lines()
        .find(|line| line.starts_with("| Previous"))
        .unwrap();
    assert!(line.contains("B3") && line.contains("→ 4"));
    fs::write(
        &exported.output_path,
        baseline.replace(line, "| Updated | -3 | =B3+7 |"),
    )
    .unwrap();
    let restored = restore_edited(&exported.output_path, None, false).unwrap();
    let sheet = member(&restored.output_path, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains("<t>Updated</t>"));
    assert!(sheet.contains("<c r=\"B3\"><v>-3</v></c>"));
    assert!(sheet.contains("<c r=\"C3\"><f>B3+7</f></c>"));
    assert!(sheet.contains("<t>Hidden cell</t>"));
    assert!(member(&restored.output_path, "xl/workbook.xml").contains("fullCalcOnLoad"));
}

#[test]
fn refuses_tampering_and_overwrites_only_known_workspace_outputs() {
    let temporary = tempfile::tempdir().unwrap();
    let source = fixture_word(temporary.path());
    let output = temporary.path().join("report.md");
    let sidecar = output.with_extension("drmd");
    fs::create_dir(&sidecar).unwrap();
    fs::write(sidecar.join("personal"), "Untouched directory").unwrap();
    let export = |overwrite, form| {
        export_roundtrip_to(&source, &output, false, overwrite, Profile::Audit, form)
    };
    assert!(export(true, SidecarForm::Directory).is_err());
    assert!(!output.exists());
    assert_eq!(
        fs::read_to_string(sidecar.join("personal")).unwrap(),
        "Untouched directory"
    );
    fs::remove_file(sidecar.join("personal")).unwrap();
    fs::remove_dir(&sidecar).unwrap();
    fs::hard_link(&source, &output).unwrap();
    assert!(export(true, SidecarForm::Directory).is_err());
    assert!(!sidecar.exists());
    assert_eq!(fs::read(&source).unwrap(), fs::read(&output).unwrap());
    fs::remove_file(&output).unwrap();

    export(false, SidecarForm::Directory).unwrap();
    assert!(matches!(
        export(false, SidecarForm::Zip),
        Err(Error::Exists(_))
    ));
    export(true, SidecarForm::Zip).unwrap();
    restore_original(&output, None, false).unwrap();
    export(true, SidecarForm::Directory).unwrap();
    fs::write(sidecar.join("reports/export-report.md"), "Tampered").unwrap();
    let destination = temporary.path().join("broken.docx");
    assert!(restore_original(&output, Some(&destination), false).is_err());
    assert!(!destination.exists());
}

#[test]
fn concurrent_writers_leave_one_matching_output_pair() {
    let directory = tempfile::tempdir().unwrap();
    let source = fixture_word(directory.path());
    let output = directory.path().join("export.md");
    let gate = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let tasks = [SidecarForm::Directory, SidecarForm::Zip].map(|form| {
            let gate = gate.clone();
            let source = &source;
            let output = &output;
            scope.spawn(move || {
                gate.wait();
                export_roundtrip_to(source, output, false, false, Profile::RoundTrip, form)
            })
        });
        tasks.map(|task| task.join().unwrap())
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(Error::Exists(_))))
            .count(),
        1
    );
    let restored = restore_original(&output, None, false).unwrap();
    assert_eq!(
        fs::read(restored.output_path).unwrap(),
        fs::read(source).unwrap()
    );
}
