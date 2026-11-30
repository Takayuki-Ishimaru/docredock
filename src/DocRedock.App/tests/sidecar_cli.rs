use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Barrier},
};

use docredock_rust::roundtrip_export::{export_roundtrip, Profile, SidecarForm};
use serde_json::Value;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
}

fn status(result: &Output) -> i32 {
    result.status.code().unwrap()
}

fn json(result: &Output) -> Value {
    serde_json::from_slice(&result.stdout).unwrap_or_else(|_| panic!("{result:?}"))
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let child = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &child);
        } else {
            fs::copy(entry.path(), child).unwrap();
        }
    }
}

fn legacy_fixture(directory: &Path) -> (PathBuf, PathBuf) {
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/DocRedock.Tests/Fixtures/Legacy");
    let markdown = directory.join("legacy.md");
    let sidecar = directory.join("legacy.drmd");
    fs::copy(fixtures.join("v0.1.7-docx.md"), &markdown).unwrap();
    copy_tree(&fixtures.join("v0.1.7-docx.drmd"), &sidecar);
    (markdown, sidecar)
}

#[test]
fn cli_rules_and_migrate_use_the_verified_current_schema() {
    let rules = cli().arg("rules").output().unwrap();
    assert_eq!(status(&rules), 0, "{rules:?}");
    let expected = include_str!("../../../docs/DRMD_AI_EDITING_RULES.md");
    assert_eq!(String::from_utf8(rules.stdout).unwrap().trim_end(), expected.trim_end());

    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let before = fs::read(&markdown).unwrap();
    let checksums = fs::read(sidecar.join("checksums.json")).unwrap();
    let migrate = |target: &str| {
        cli().arg("migrate").arg(&markdown)
            .args(["--to-schema", target, "--json"]).output().unwrap()
    };
    let current = migrate("1.1");
    assert_eq!(status(&current), 0, "{current:?}");
    assert_eq!(json(&current)["schema_version"], "1.1");
    assert_eq!(json(&current)["migrated"], false);
    assert_eq!(status(&migrate("2.0")), 4);
    assert_eq!(fs::read(&markdown).unwrap(), before);
    assert_eq!(fs::read(sidecar.join("checksums.json")).unwrap(), checksums);
    fs::write(sidecar.join("source/original.docx"), b"changed").unwrap();
    assert_ne!(status(&migrate("1.1")), 0);
}

#[test]
fn cli_converts_legacy_sidecar_in_place_and_preserves_f0() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let projection_bytes = fs::read(&markdown).unwrap();
    let original_bytes = fs::read(sidecar.join("source/original.docx")).unwrap();
    let checksums = fs::read(sidecar.join("checksums.json")).unwrap();

    let pack = cli()
        .arg("pack")
        .arg(&markdown)
        .args(["--sidecar", "--in-place", "--json"])
        .output()
        .unwrap();
    assert_eq!(status(&pack), 0, "{pack:?}");
    assert!(sidecar.is_file());
    let verify = cli().arg("verify").arg(&markdown).output().unwrap();
    assert_eq!(status(&verify), 0, "{verify:?}");

    let unpack = cli()
        .arg("unpack")
        .arg(&sidecar)
        .args(["--in-place", "--json"])
        .output()
        .unwrap();
    assert_eq!(status(&unpack), 0, "{unpack:?}");
    assert_eq!(json(&pack)["entry_count"], json(&unpack)["entry_count"]);
    assert!(sidecar.is_dir());
    assert_eq!(fs::read(&markdown).unwrap(), projection_bytes);
    assert_eq!(fs::read(sidecar.join("checksums.json")).unwrap(), checksums);

    let restored = temporary.path().join("restored.docx");
    let result = cli()
        .arg("restore")
        .arg(&markdown)
        .arg("-o")
        .arg(&restored)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert_eq!(json(&result)["fidelity"], "F0");
    assert_eq!(fs::read(restored).unwrap(), original_bytes);
}

#[test]
fn in_place_commands_refuse_wrong_form_and_tampering() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let member = sidecar.join("source/original.docx");
    let original_bytes = fs::read(&member).unwrap();
    let output = temporary.path().join("separate.drmd");
    let pack = cli()
        .arg("pack")
        .arg(&markdown)
        .args(["--sidecar", "--in-place", "--output"])
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(status(&pack), 2, "{pack:?}");
    assert!(!output.exists());
    let wrong_form = cli()
        .arg("unpack")
        .arg(&sidecar)
        .arg("--in-place")
        .output()
        .unwrap();
    assert_ne!(status(&wrong_form), 0, "{wrong_form:?}");
    assert_eq!(fs::read(&member).unwrap(), original_bytes);

    fs::write(&member, b"tampered").unwrap();
    let pack = cli()
        .arg("pack")
        .arg(&markdown)
        .args(["--sidecar", "--in-place"])
        .output()
        .unwrap();
    assert_ne!(status(&pack), 0, "{pack:?}");
    assert_eq!(fs::read(&member).unwrap(), b"tampered");

    fs::write(&member, original_bytes).unwrap();
    let pack = cli().arg("pack").arg(&markdown).output().unwrap();
    assert_eq!(status(&pack), 0, "{pack:?}");
    let bundle = markdown.with_extension("drmdpkg");
    let bundle_bytes = fs::read(&bundle).unwrap();
    let wrong_form = cli()
        .arg("unpack")
        .arg(&bundle)
        .arg("--in-place")
        .output()
        .unwrap();
    assert_ne!(status(&wrong_form), 0, "{wrong_form:?}");
    assert_eq!(fs::read(&bundle).unwrap(), bundle_bytes);
}

#[test]
fn only_one_in_place_pack_can_change_a_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let start = Arc::new(Barrier::new(2));
    let outcomes = std::thread::scope(|scope| {
        let run = || {
            start.wait();
            cli()
                .arg("pack")
                .arg(&markdown)
                .args(["--sidecar", "--in-place"])
                .output()
                .unwrap()
        };
        let first = scope.spawn(run);
        let second = scope.spawn(run);
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        outcomes.iter().filter(|result| status(result) == 0).count(),
        1,
        "{outcomes:?}"
    );
    assert!(sidecar.is_file());
    let verify = cli().arg("verify").arg(&markdown).output().unwrap();
    assert_eq!(status(&verify), 0, "{verify:?}");
}

#[cfg(unix)]
#[test]
fn in_place_pack_does_not_replace_a_linked_sidecar() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let moved = temporary.path().join("moved.drmd");
    fs::rename(&sidecar, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &sidecar).unwrap();
    let pack = cli()
        .arg("pack")
        .arg(&markdown)
        .args(["--sidecar", "--in-place"])
        .output()
        .unwrap();
    assert_ne!(status(&pack), 0, "{pack:?}");
    assert!(sidecar.is_symlink());
    assert!(moved.join("manifest.json").is_file());
}

#[test]
fn cli_verifies_packs_and_unpacks_a_legacy_directory_sidecar() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    for path in [&markdown, &sidecar] {
        let result = cli()
            .arg("verify")
            .arg(path)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(status(&result), 0, "{result:?}");
        let report = json(&result);
        assert_eq!(report["valid"], true);
        assert_eq!(report["projection_changed"], false);
        assert_eq!(report["format"], "docx");
    }

    let result = cli().arg("inspect").arg(&markdown).output().unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("Byte restore: true"));

    let result = cli().arg("pack").arg(&markdown).output().unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    let bundle = markdown.with_extension("drmdpkg");
    let result = cli().arg("verify").arg(&bundle).output().unwrap();
    assert_eq!(status(&result), 0, "{result:?}");

    let result = cli()
        .arg("unpack")
        .arg(&bundle)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    let report = json(&result);
    let unpacked = Path::new(report["markdown_path"].as_str().unwrap());
    assert_eq!(fs::read(unpacked).unwrap(), fs::read(&markdown).unwrap());
    let restored = temporary.path().join("restored.docx");
    let result = cli()
        .arg("restore")
        .arg(unpacked)
        .arg("-o")
        .arg(&restored)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert_eq!(json(&result)["fidelity"], "F0");
    assert_eq!(
        fs::read(restored).unwrap(),
        fs::read(sidecar.join("source/original.docx")).unwrap()
    );
}

#[test]
fn cli_converts_sidecar_forms_without_changing_the_markdown_or_input() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, sidecar) = legacy_fixture(temporary.path());
    let before = fs::read(&markdown).unwrap();
    let zip = temporary.path().join("copy.drmd");
    let result = cli()
        .arg("pack")
        .arg(&markdown)
        .args(["--sidecar", "--output"])
        .arg(&zip)
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    let result = cli()
        .arg("verify")
        .arg(&zip)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert_eq!(json(&result)["format"], "docx");
    let output = temporary.path().join("copy-directory.drmd");
    let result = cli()
        .arg("unpack")
        .arg(&zip)
        .arg("--output")
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert_eq!(
        fs::read(output.join("checksums.json")).unwrap(),
        fs::read(sidecar.join("checksums.json")).unwrap(),
    );
    assert!(zip.is_file());
    assert_eq!(fs::read(markdown).unwrap(), before);
}

#[test]
fn cli_rejects_tampered_bundles_and_preserves_existing_directories() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, _) = legacy_fixture(temporary.path());
    assert_eq!(
        status(&cli().arg("pack").arg(&markdown).output().unwrap()),
        0
    );
    let bundle = markdown.with_extension("drmdpkg");
    let mut archive = zip::ZipArchive::new(File::open(&bundle).unwrap()).unwrap();
    let tampered = temporary.path().join("changed.drmdpkg");
    let mut zip = zip::ZipWriter::new(File::create(&tampered).unwrap());
    for index in 0..archive.len() {
        let mut member = archive.by_index(index).unwrap();
        let name = member.name().unwrap().into_owned();
        zip.start_file(&name, zip::write::SimpleFileOptions::default())
            .unwrap();
        if name.ends_with("source/original.docx") {
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            bytes[0] ^= 1;
            zip.write_all(&bytes).unwrap();
        } else {
            std::io::copy(&mut member, &mut zip).unwrap();
        }
    }
    zip.finish().unwrap();
    let output = temporary.path().join("must-stay-absent");
    let result = cli()
        .arg("unpack")
        .arg(&tampered)
        .arg("--output")
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(status(&result), 3, "{result:?}");
    assert!(!output.exists());
    fs::create_dir(&output).unwrap();
    fs::write(output.join("keep"), b"untouched").unwrap();
    let result = cli()
        .arg("unpack")
        .arg(&bundle)
        .arg("--force")
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(status(&result), 2, "{result:?}");
    assert_eq!(fs::read(output.join("keep")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
}

#[test]
fn only_one_unpack_can_publish_a_given_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, _) = legacy_fixture(temporary.path());
    assert_eq!(
        status(&cli().arg("pack").arg(&markdown).output().unwrap()),
        0
    );
    let bundle = markdown.with_extension("drmdpkg");
    let output = temporary.path().join("shared");
    let barrier = Arc::new(Barrier::new(2));
    let results: Vec<_> = (0..2)
        .map(|_| {
            let (barrier, bundle, output) = (barrier.clone(), bundle.clone(), output.clone());
            std::thread::spawn(move || {
                barrier.wait();
                status(
                    &cli()
                        .arg("unpack")
                        .arg(&bundle)
                        .arg("-o")
                        .arg(&output)
                        .output()
                        .unwrap(),
                )
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(
        results.iter().filter(|&&value| value == 0).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results.iter().filter(|&&value| value == 2).count(),
        1,
        "{results:?}"
    );
    assert!(output.join("legacy.md").is_file());
    assert!(output.join("legacy.drmd").is_dir());
}

#[test]
fn default_restore_selects_validated_edits_and_verify_marks_them_changed() {
    let temporary = tempfile::tempdir().unwrap();
    let input = temporary.path().join("original.docx");
    let mut zip = zip::ZipWriter::new(File::create(&input).unwrap());
    let content = [
        ("word/document.xml", concat!(
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>",
            "<w:p><w:r><w:t>Original phrase</w:t></w:r></w:p><w:sectPr/></w:body></w:document>",
        )),
        ("_rels/.rels", concat!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" ",
            "Target=\"word/document.xml\"/></Relationships>",
        )),
    ];
    for (name, text) in content {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let projection = temporary.path().join("projection");
    let exported = export_roundtrip(
        &input,
        &projection,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    assert!(exported.editable);
    let markdown = exported.output_path;
    let edited = fs::read_to_string(&markdown)
        .unwrap()
        .replace("Original phrase", "Restored phrase");
    fs::write(&markdown, &edited).unwrap();
    let result = cli()
        .arg("verify")
        .arg(&markdown)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 1, "{result:?}");
    assert_eq!(json(&result)["projection_changed"], true);
    let bundle = markdown.with_extension("drmdpkg");
    assert_eq!(
        status(&cli().arg("pack").arg(&markdown).output().unwrap()),
        0
    );
    let result = cli()
        .arg("verify")
        .arg(&bundle)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&result), 1, "{result:?}");
    assert_eq!(json(&result)["projection_changed"], true);
    let output = temporary.path().join("edited.docx");
    let refused = cli()
        .arg("restore")
        .arg(&markdown)
        .args(["--original-only", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(status(&refused), 4, "{refused:?}");
    assert!(!output.exists());
    let restored = cli()
        .arg("restore")
        .arg(&markdown)
        .arg("-o")
        .arg(&output)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(status(&restored), 0, "{restored:?}");
    assert_eq!(json(&restored)["fidelity"], "F1");
    let mut archive = zip::ZipArchive::new(File::open(output).unwrap()).unwrap();
    let mut restored = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut restored)
        .unwrap();
    assert!(restored.contains("Restored phrase"));
}

#[test]
fn unrelated_markdown_is_refused_even_with_a_matching_sidecar_name() {
    let temporary = tempfile::tempdir().unwrap();
    let (markdown, _) = legacy_fixture(temporary.path());
    fs::write(&markdown, "Unrelated readable Markdown\n").unwrap();
    let verify = cli().arg("verify").arg(&markdown).output().unwrap();
    let pack = cli().arg("pack").arg(&markdown).output().unwrap();
    assert_eq!(status(&verify), 2, "{verify:?}");
    assert_eq!(status(&pack), 2, "{pack:?}");
    assert!(!markdown.with_extension("drmdpkg").exists());
}

#[test]
fn cli_passes_worksheet_selection_to_stdout_and_finishes_without_unknown_outputs() {
    let temporary = tempfile::tempdir().unwrap();
    let input = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/workbook_base.xlsx");
    let result = cli()
        .arg("export")
        .arg(&input)
        .args(["--sheets=Summary", "--ocr", "off", "--output", "-"])
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("Summary"));
    let output = temporary.path().join("unknown.html");
    let result = cli()
        .arg("export")
        .arg(&input)
        .args([
            "--format",
            "html",
            "--sheets",
            "Not a worksheet",
            "--output",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert_ne!(status(&result), 0, "{result:?}");
    assert!(!output.exists());
}

#[test]
fn automatic_pdf_ocr_uses_an_existing_text_layer() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/onecol.pdf");
    let result = cli()
        .arg("export")
        .arg(&input)
        .args([
            "--allow-pdf",
            "--ocr",
            "auto",
            "--ocr-lang",
            "missing-test-language",
            "-o",
            "-",
        ])
        .output()
        .unwrap();
    assert_eq!(status(&result), 0, "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("Revenue policy"));
}
