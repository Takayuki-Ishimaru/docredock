use base64::{engine::general_purpose::STANDARD, Engine};
use docredock_rust::{html, ocr, read_slide_layouts, source};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures")
        .join(relative)
}

#[test]
fn cli_saves_an_office_image_without_replacing_the_source() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("元の文書.docx");
    fs::copy(fixture("Evaluation/V030/image_nospace.docx"), &input).unwrap();
    let original = fs::read(&input).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&original)).unwrap();
    let media = archive
        .file_names()
        .find_map(|name| {
            name.ok()
                .filter(|name| name.starts_with("word/media/") && !name.ends_with('/'))
                .map(|name| name.into_owned())
        })
        .unwrap();
    let mut bytes = Vec::new();
    archive
        .by_name(&media)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    let run = |selector: &str, value: &str, output: Option<&Path>, overwrite| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_docredock-rust"));
        command
            .arg("source")
            .arg(&input)
            .args([selector, value, "--json"]);
        if let Some(output) = output {
            command.arg("--output").arg(output);
        }
        if overwrite {
            command.arg("--force");
        }
        command.output().unwrap()
    };
    let path = directory.path().join("取得結果.png");
    let result = run("--image", &media, Some(&path), false);
    assert!(result.status.success(), "{result:?}");
    let metadata: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(metadata["image_returned"], false);
    assert_eq!(metadata["saved_path"], path.to_string_lossy().as_ref());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::write(&path, b"sentinel").unwrap();
    assert!(!run("--image", &media, Some(&path), false).status.success());
    assert_eq!(fs::read(&path).unwrap(), b"sentinel");
    assert!(run("--part", &media, Some(&path), true).status.success());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(!run("--image", &media, Some(&input), true).status.success());
    assert_eq!(fs::read(&input).unwrap(), original);
    let text = directory.path().join("never-created.xml");
    assert!(!run("--part", "word/document.xml", Some(&text), false)
        .status
        .success());
    assert!(!text.exists());

    let temporary = run("--image", &media, None, false);
    assert!(temporary.status.success(), "{temporary:?}");
    let metadata: Value = serde_json::from_slice(&temporary.stdout).unwrap();
    let temporary = Path::new(metadata["saved_path"].as_str().unwrap());
    assert_eq!(fs::read(temporary).unwrap(), bytes);
    fs::remove_file(temporary).unwrap();
}

#[test]
fn native_html_resolves_chart_caches_from_an_actual_presentation() {
    let source = fixture("Pptx/complex-design-doc.pptx");
    let slides = read_slide_layouts(&source).unwrap();
    let slide = slides.iter().find(|slide| slide.slide_number == 8).unwrap();
    assert!(slide.svg.matches("data-docredock-kind=\"chart\"").count() >= 2);
    assert!(slide.svg.contains("data-point=\"2\" data-value=\"9\""));
    assert!(slide.svg.contains("data-point=\"0\" data-value=\"58\""));
    let target = tempfile::tempdir().unwrap();
    let result =
        html::export_html(&source, target.path(), false, false, html::Layout::Source).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    let data = html
        .split("data:image/svg+xml;base64,")
        .filter_map(|part| part.split_once('"').map(|p| p.0))
        .skip(1)
        .map(|part| STANDARD.decode(part).unwrap())
        .collect::<Vec<_>>();
    assert!(data
        .iter()
        .any(|bytes| bytes.as_slice() == slide.svg.as_bytes()));
    assert!(!html.contains("<script"));
}

#[test]
fn native_slide_layout_projects_combination_chart_cache_parts() {
    const CHART_PART: &str = "ppt/charts/chart1.xml";
    let source = fixture("Pptx/complex-design-doc.pptx");
    let folder = tempfile::tempdir().unwrap();
    let annotated = folder.path().join("combination.pptx");
    let mut original = zip::ZipArchive::new(fs::File::open(source).unwrap()).unwrap();
    let mut output = zip::ZipWriter::new(fs::File::create(&annotated).unwrap());
    for index in 0..original.len() {
        let mut part = original.by_index(index).unwrap();
        if part.name().unwrap() != CHART_PART {
            output.raw_copy_file(part).unwrap();
            continue;
        }
        let mut xml = String::new();
        part.read_to_string(&mut xml).unwrap();
        xml = xml
            .replacen("<c:barChart>", "<c:bar3DChart>", 1)
            .replacen(
                "</c:barChart>",
                r#"<c:axId val="1234567"/></c:bar3DChart>"#,
                1,
            )
            .replacen(
                "</c:plotArea>",
                r#"<c:serAx><c:axId val="1234567"/></c:serAx></c:plotArea>"#,
                1,
            );
        let insertion = xml.find("</c:bar3DChart>").unwrap() + "</c:bar3DChart>".len();
        xml.insert_str(insertion, concat!(
            r#"<c:lineChart><c:ser><c:tx><c:v>Additional series</c:v></c:tx><c:val><c:numLit>"#,
            r#"<c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt><c:pt idx="2"><c:v>18</c:v></c:pt>"#,
            r#"</c:numLit></c:val></c:ser><c:axId val="-2068027336"/><c:axId val="-2113994440"/></c:lineChart>"#
        ));
        output
            .start_file(CHART_PART, zip::write::SimpleFileOptions::default())
            .unwrap();
        output.write_all(xml.as_bytes()).unwrap();
    }
    output.finish().unwrap();
    let slides = read_slide_layouts(&annotated).unwrap();
    let slide = slides.iter().find(|slide| slide.slide_number == 8).unwrap();
    assert!(slide.svg.contains(r#"data-chart-projection="flat-3d""#));
    assert_eq!(
        slide
            .svg
            .matches(r#"data-axis-min="0" data-axis-max="18""#)
            .count(),
        2
    );
    assert!(slide
        .svg
        .contains(r#"<circle data-point="2" data-value="18""#));
}

#[test]
fn native_word_layout_resolves_only_visible_internal_chart_parts() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("chart.docx");
    let drawing = |id, relationship, hidden| {
        format!(
            r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="3048000" cy="1714500"/><wp:docPr id="{id}" {hidden}/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="{relationship}"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
        )
    };
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>{}{}{}</w:body></w:document>"#,
        drawing(1, "rChart", ""),
        drawing(2, "rExternal", ""),
        drawing(3, "rHidden", r#"hidden="1""#)
    );
    let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
      <Relationship Id="rChart" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/>
      <Relationship Id="rExternal" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" TargetMode="External" Target="https://example.invalid/chart.xml"/>
      <Relationship Id="rHidden" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/does-not-exist.xml"/>
    </Relationships>"#;
    let chart = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart><c:view3D><c:rotX val="25"/><c:rotY val="25"/></c:view3D><c:plotArea><c:pie3DChart><c:ser><c:val><c:numLit>
      <c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt>
    </c:numLit></c:val></c:ser></c:pie3DChart></c:plotArea></c:chart></c:chartSpace>"#;
    let mut zip = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    for (path, content) in [
        ("word/document.xml", document.as_str()),
        ("word/_rels/document.xml.rels", relationships),
        ("word/charts/chart1.xml", chart),
    ] {
        zip.start_file(path, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let result =
        html::export_html(&source, folder.path(), false, false, html::Layout::Source).unwrap();
    let doc = fs::read_to_string(result.output_path).unwrap();
    let svgs: Vec<String> = doc
        .split("data:image/svg+xml;base64,")
        .skip(1)
        .map(|value| {
            String::from_utf8(STANDARD.decode(value.split('"').next().unwrap()).unwrap()).unwrap()
        })
        .collect();
    assert_eq!(svgs.len(), 1);
    assert!(svgs[0].contains(r#"data-chart-projection="orthographic-3d""#));
    assert!(svgs[0].contains(r#"data-chart-depth-face="pie-edge""#));
    assert!(svgs[0].contains(r#"data-point="1" data-value="9""#));
    assert_eq!(doc.matches("[Word drawing]").count(), 1);
    assert!(!doc.contains("example.invalid"));
}

#[test]
fn source_reads_workbook_range_and_presentation_order() {
    let workbook = fixture("Evaluation/V030/workbook_base.xlsx");
    let inventory = source::read(&workbook, source::Selector::Inventory, false, 0, 50).unwrap();
    assert!(inventory.data["sheets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|sheet| sheet["name"] == "Summary"));
    let sheet = source::read(
        &workbook,
        source::Selector::Sheet("Summary", Some("A1:C1")),
        false,
        0,
        50,
    )
    .unwrap();
    let cells = sheet.data["cells"].as_array().unwrap();
    assert!(cells
        .iter()
        .any(|cell| cell["address"] == "A1" && cell["value"] == "Financial summary"));
    assert!(cells
        .iter()
        .all(|cell| cell["address"].as_str().unwrap().ends_with('1')));
    let presentation = fixture("Pptx/schedule-shape-grid-gapped.pptx");
    let slide = source::read(&presentation, source::Selector::Slide(1), false, 0, 60).unwrap();
    assert_eq!(slide.data["kind"], "slide");
    assert_eq!(slide.data["slide"], 1);
    assert_eq!(slide.data["next_offset"], 60);
}

#[test]
fn both_pdf_paths_refuse_inline_redactions_with_indirect_subtypes() {
    use lopdf::{dictionary, Document, Object};
    let mut doc = Document::load(fixture("Evaluation/V030/onecol.pdf")).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let redaction = doc.add_object(Object::Name(b"Redact".to_vec()));
    doc.get_object_mut(page)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Annots",
            vec![Object::Dictionary(dictionary! { "Subtype" => redaction })],
        );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("redaction.pdf");
    doc.save(&path).unwrap();
    let text = docredock_rust::read_document(&path, true)
        .unwrap_err()
        .to_string();
    let visual = ocr::rasterize_pdf_page(&path, 1).unwrap_err().to_string();
    assert!(text.contains("redaction"));
    assert!(visual.contains("redaction"));
}

fn mcp(calls: &[Value]) -> Vec<Value> {
    let mut process = Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    for (idx, call) in calls.iter().enumerate() {
        let mut call = call.clone();
        call["jsonrpc"] = json!("2.0");
        call["id"] = json!(idx + 1);
        writeln!(input, "{call}").unwrap();
    }
    drop(input);
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success());
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn call(name: &str, args: Value) -> Value {
    json!({"method": "tools/call", "params": {"name": name, "arguments": args}})
}

#[test]
fn mcp_returns_actual_office_image_data_and_positioned_pdf_text() {
    let image_doc = fixture("Evaluation/V030/image_nospace.docx");
    let paper = fixture("Evaluation/V030/onecol.pdf");
    let read = mcp(&[
        call(
            "read_source",
            json!({"path": image_doc, "image": "word/media/image1.png"}),
        ),
        call(
            "read_source",
            json!({"path": paper, "page": 1, "allow_pdf": true, "max_chars": 25}),
        ),
    ]);
    let image = &read[0]["result"];
    assert_eq!(image["isError"], false, "{image}");
    assert_eq!(image["structuredContent"]["media_type"], "image/png");
    assert_eq!(
        image["structuredContent"]["image"]["media_type"],
        "image/png"
    );
    assert!(image["structuredContent"]["image"]["size"].is_number());
    let encoded = image["content"][1]["data"].as_str().unwrap();
    assert!(STANDARD
        .decode(encoded)
        .unwrap()
        .starts_with(b"\x89PNG\r\n\x1a\n"));
    let pdf = &read[1]["result"]["structuredContent"];
    assert_eq!(pdf["page"], 1, "{:?}", read[1]);
    assert!(pdf["lines"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Revenue policy."));
    assert!(pdf["lines"][0]["x"].as_f64().is_some());
    assert!(pdf["next_offset"].is_number());
}

#[test]
fn mcp_exports_and_reads_a_verified_ai_package_with_review_and_pagination() {
    let path = fixture("Evaluation/V030/workbook_base.xlsx");
    let target = tempfile::tempdir().unwrap();
    let export = mcp(&[
        json!({"method": "tools/list"}),
        call(
            "export_ai_package",
            json!({"path": path, "output_dir": target.path(), "chunk_chars": 128}),
        ),
        call(
            "export_html",
            json!({"path": path, "output_dir": target.path(), "office_layout": "structured"}),
        ),
        call(
            "read_source",
            json!({"path": path, "sheet": "Summary", "range": "A1"}),
        ),
    ]);
    let list = export[0]["result"]["tools"].as_array().unwrap();
    for tool in [
        "export_html",
        "export_ai_package",
        "package_review",
        "package_search",
        "package_read",
        "read_source",
    ] {
        assert!(
            list.iter().any(|registered| registered["name"] == tool),
            "{tool}"
        );
    }
    for response in &export[1..] {
        assert_eq!(response["result"]["isError"], false, "{response}");
    }
    let package = export[1]["result"]["structuredContent"]["package_path"]
        .as_str()
        .unwrap();
    assert_eq!(
        Path::new(package),
        target.path().join("workbook_base-package")
    );
    assert!(Path::new(package).join("manifest.json").is_file());
    assert_eq!(
        list.iter()
            .find(|tool| tool["name"] == "export_ai_package")
            .unwrap()["inputSchema"]["properties"]["package_format"]["default"],
        "dir"
    );
    let reads = mcp(&[
        call("package_review", json!({"package": package})),
        call(
            "package_search",
            json!({"package": package, "query": "Item"}),
        ),
        call(
            "package_read",
            json!({"package": package, "part": "part-0001"}),
        ),
        call(
            "package_search",
            json!({"package": package, "query": "Item", "allow_review": true}),
        ),
        call(
            "package_read",
            json!({"package": package, "part": "part-0001", "allow_review": true, "max_chars": 8}),
        ),
    ]);
    let data = reads
        .iter()
        .map(|line| &line["result"]["structuredContent"])
        .collect::<Vec<_>>();
    assert_eq!(data[0]["review_required"], true, "{reads:?}");
    for (reply, blocked) in reads[1..=2].iter().zip(&data[1..=2]) {
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(blocked["status"], "review_required");
        assert_eq!(blocked["exit_code"], 11);
        assert!(blocked.get("markdown").is_none() && blocked.get("matches").is_none());
        assert!(!blocked.to_string().contains("Financial summary"));
    }
    assert!(data[3].to_string().contains("Item"));
    let prefix = data[4]["markdown"].as_str().unwrap();
    let offset = data[4]["next_offset"].as_u64().unwrap();
    let suffix = mcp(&[call(
        "package_read",
        json!({
            "package": package, "part": "part-0001", "allow_review": true, "offset": offset, "source_detail": "compact"
        }),
    )]);
    let suffix = suffix[0]["result"]["structuredContent"]["markdown"]
        .as_str()
        .unwrap();
    assert!(format!("{prefix}{suffix}").contains("Item"));
    let read_cli = |allow, json| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_docredock-rust"));
        command.args(["package", "read", package, "--part", "part-0001"]);
        if allow {
            command.arg("--allow-review");
        }
        if json {
            command.arg("--json");
        }
        command.output().unwrap()
    };
    let blocked = read_cli(false, true);
    assert_eq!(blocked.status.code(), Some(11));
    assert!(blocked.stdout.is_empty());
    let response = read_cli(true, true);
    assert!(response.status.success());
    assert!(
        serde_json::from_slice::<Value>(&response.stdout).unwrap()["markdown"]
            .as_str()
            .unwrap()
            .contains("Item")
    );
    let plain = read_cli(true, false);
    assert!(plain.status.success());
    assert_eq!(plain.stdout, format!("{prefix}{suffix}").as_bytes());
    let old_manifest = fs::read(Path::new(package).join("manifest.json")).unwrap();
    let final_marker = Path::new(package).join("unrelated.txt");
    fs::write(&final_marker, "keep existing directory contents").unwrap();
    let refused = mcp(&[call(
        "export_ai_package",
        json!({"path": path, "output_dir": target.path(), "overwrite": true}),
    )]);
    assert_eq!(
        refused[0]["result"]["structuredContent"]["error"]["code"],
        "output_exists"
    );
    assert_eq!(
        fs::read(Path::new(package).join("manifest.json")).unwrap(),
        old_manifest
    );
    assert_eq!(
        fs::read_to_string(final_marker).unwrap(),
        "keep existing directory contents"
    );
    assert!(fs::read_dir(target.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".docredock-ai-")
    }));
}

#[test]
fn package_cli_matches_plain_review_search_and_optional_hidden_content_gate() {
    use sha2::{Digest, Sha256};

    let path = fixture("Evaluation/V030/workbook_base.xlsx");
    let target = tempfile::tempdir().unwrap();
    let package = target.path().join("prepared");
    docredock_rust::ai_package::export_ai_package_directory_to_with_options(
        &path,
        &package,
        false,
        128,
        &[],
        false,
    )
    .unwrap();
    let run = |action: &str, options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
            .arg("package")
            .arg(action)
            .arg(&package)
            .args(options)
            .output()
            .unwrap()
    };
    let review = run("review", &[]);
    assert!(review.status.success());
    assert_eq!(review.stdout, fs::read(package.join("review.md")).unwrap());
    let review = run("review", &["--json", "--fail-on-review"]);
    assert_eq!(review.status.code(), Some(11));
    let result: Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(result["conversion_review"]["required"], true);
    assert_eq!(result["affected_parts"], result["parts"]);
    assert_eq!(result["affected_parts_scope"], "package");

    let manifest_path = package.join("manifest.json");
    let report_path = package.join("report.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let mut report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    report["review"]["required"] = json!(false);
    report["summary"]["review_items_detected"] = json!(false);
    report["summary"]["hidden_content_included"] = json!(true);
    manifest["content_policy"] = json!("complete");
    manifest["token_estimate_multiplier"] = json!(2.5);
    let write_report = |manifest: &mut Value, report: &Value| {
        let bytes = serde_json::to_vec(report).unwrap();
        let entry = manifest["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["path"] == "report.json")
            .unwrap();
        entry["sha256"] = json!(Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>());
        entry["bytes"] = json!(bytes.len());
        fs::write(&report_path, bytes).unwrap();
        fs::write(&manifest_path, serde_json::to_vec(manifest).unwrap()).unwrap();
    };
    write_report(&mut manifest, &report);

    let plain = run("search", &["Item"]);
    assert!(plain.status.success(), "{plain:?}");
    let plain = String::from_utf8(plain.stdout).unwrap();
    assert!(plain.starts_with("part-0001 — ") && plain.contains("Item"));
    let json = run("search", &["Item", "--json"]);
    assert!(json.status.success());
    let json: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(json["token_estimate_multiplier"], 2.5);
    assert_eq!(json["matches"][0]["token_estimate_multiplier"], 2.5);
    assert_eq!(json["review_required"], false);
    let blocked = run("search", &["Item", "--json", "--require-hidden-review"]);
    assert_eq!(blocked.status.code(), Some(11));
    assert!(blocked.stdout.is_empty());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("hidden_content"));
    let blocked = run("read", &["part-0001", "--require-hidden-review"]);
    assert_eq!(blocked.status.code(), Some(11));
    assert!(blocked.stdout.is_empty());
    let allowed = run(
        "read",
        &[
            "part-0001",
            "--require-hidden-review",
            "--allow-review",
            "--with-sources",
            "--json",
        ],
    );
    assert!(allowed.status.success(), "{allowed:?}");
    let allowed: Value = serde_json::from_slice(&allowed.stdout).unwrap();
    assert_eq!(allowed["review_required"], true);
    assert_eq!(allowed["token_estimate_multiplier"], 2.5);
    assert!(allowed["sources"][0]["source_id"].is_string());
    assert!(allowed["sources"][0]["node_ids"].is_array());
    assert!(allowed["locations"][0]["label"].is_string());
    let invalid = run("read", &["part-0001", "--with-sources"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());

    report["sharing_review"] = json!({
        "required": false, "revisions_present": true, "revisions_included": true,
        "deleted_text_included": true, "revisions_policy": "markup", "deleted_text": "NEVER_EXPOSE"
    });
    write_report(&mut manifest, &report);
    let review = run("review", &["--json", "--fail-on-review"]);
    assert_eq!(review.status.code(), Some(11));
    assert!(!String::from_utf8_lossy(&review.stdout).contains("NEVER_EXPOSE"));
    let review: Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(
        review["revision_sharing"]["details"]["deleted_text_included"],
        true
    );
    assert_eq!(review["stop_reasons"], json!(["revision_sharing"]));
    let blocked = run("read", &["part-0001"]);
    assert_eq!(blocked.status.code(), Some(11));
    assert!(blocked.stdout.is_empty());

    fs::write(&report_path, b"changed after verification").unwrap();
    let tampered = run("read", &["part-0001", "--allow-review"]);
    assert!(!tampered.status.success() && tampered.stdout.is_empty());

    manifest["schema_version"] = json!("\u{001b}[2J");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let malformed = run("search", &["Item"]);
    assert!(!malformed.status.success() && malformed.stdout.is_empty());
    assert!(String::from_utf8_lossy(&malformed.stderr).contains(r"\x1b[2J"));
    assert!(!malformed.stderr.contains(&0x1b));
}

fn package_parts(path: &Path, parts: &[(&str, &str)]) {
    let mut package = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, content) in parts {
        package
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        package.write_all(content.as_bytes()).unwrap();
    }
    package.finish().unwrap();
}

#[test]
fn mcp_ai_package_auto_ocr_keeps_native_pdf_text() {
    let directory = tempfile::tempdir().unwrap();
    let paper = fixture("Evaluation/V030/onecol.pdf");
    let responses = mcp(&[
        call(
            "export_ai_package",
            json!({
                "path": paper, "output_dir": directory.path(), "allow_pdf": true, "package_format": "zip",
                "ocr": "auto", "content_policy": "sanitized", "ocr_language": "unavailable_language",
            }),
        ),
        call(
            "export_ai_package",
            json!({
                "path": paper, "output_dir": directory.path(), "ocr": "on", "overwrite": true,
            }),
        ),
    ]);
    let package = &responses[0]["result"];
    assert_eq!(package["isError"], false, "{package}");
    assert_eq!(responses[1]["result"]["isError"], true);
    let path = package["structuredContent"]["package_path"]
        .as_str()
        .unwrap();
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let manifest: Value =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["content_policy"], "sanitized");
    assert_eq!(manifest["locations"][0]["page_number"], 1);
    let report: Value = serde_json::from_reader(archive.by_name("report.json").unwrap()).unwrap();
    assert_eq!(report["diagnostics"][0]["code"], "RustTextProjection");
}

#[test]
fn legacy_export_options_project_only_selected_visible_sheets_and_preserve_ai_anchors() {
    use std::io::Read as _;
    let target = tempfile::tempdir().unwrap();
    let workbook = target.path().join("selection.xlsx");
    let mut rows =
        "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>THIS HEADER</t></is></c></row>".to_owned();
    for row in 2..=14 {
        rows.push_str(&format!("<row r=\"{row}\"><c r=\"A{row}\" t=\"inlineStr\"><is><t>SELECTED row {row} enough text for repeated headers</t></is></c></row>"));
    }
    let sheet = format!(
        "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows}</sheetData></worksheet>"
    );
    package_parts(
        &workbook,
        &[
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>
            <sheet name="Ignored" sheetId="1" r:id="r1"/><sheet name="Targets" sheetId="2" r:id="r2"/>
            <sheet name="Secret" sheetId="3" state="veryHidden" r:id="r3"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
            <Relationship Id="r2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
            <Relationship Id="r3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet3.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", "<unselected malformed sheet"),
            ("xl/worksheets/sheet2.xml", &sheet),
            (
                "xl/worksheets/sheet3.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>NEVER EXPOSE SECRET SHEET</t></is></c></row></sheetData></worksheet>"#,
            ),
        ],
    );
    let blocked_directory = target.path().join("blocked");
    let complete_directory = target.path().join("complete");
    let without_revisions_directory = target.path().join("no-revision-history");
    let responses = mcp(&[
        call(
            "export_markdown",
            json!({"path": workbook, "output_dir": target.path(),
            "content_policy":"sanitized", "revisions":"final", "sheets":" targets ", "lang":"ja"}),
        ),
        call(
            "export_html",
            json!({"path": workbook, "output_dir": target.path(),
            "sheets":"Targets", "ocr":"off", "office_layout":"source"}),
        ),
        call(
            "export_ai_package",
            json!({"path": workbook, "output_dir": target.path(),
            "sheets":"Targets", "table_row_blocks":true, "chunk_chars":128, "package_format":"zip"}),
        ),
        call(
            "export_markdown",
            json!({"path": workbook, "output_dir": blocked_directory,
            "sheets":"Targets,Secret"}),
        ),
        call(
            "export_markdown",
            json!({"path": workbook, "output_dir": complete_directory,
            "content_policy":"complete", "sheets":"Targets,Secret"}),
        ),
        call(
            "export_markdown",
            json!({"path": workbook, "output_dir": without_revisions_directory,
            "revisions":"reject", "sheets":"Targets"}),
        ),
        call("read_source", json!({"path": workbook, "node": "s2-b1"})),
    ]);
    for response in &responses[..3] {
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{response}");
        let summary = &result["structuredContent"];
        assert_eq!(summary["schema"], "docredock.export.v2");
        assert!(summary["results"][0]["output"].is_string());
        assert!(summary["results"][0]["exit_code"].is_number());
    }
    assert_eq!(responses[3]["result"]["isError"], true);
    assert!(responses[3]["result"]["structuredContent"]["error"]["code"].is_string());
    assert!(!blocked_directory.exists());
    assert_eq!(
        responses[4]["result"]["isError"], false,
        "{:?}",
        responses[4]
    );
    assert!(responses[4].to_string().contains("HiddenContentIncluded"));
    assert!(fs::read_to_string(complete_directory.join("selection.md"))
        .unwrap()
        .contains("NEVER EXPOSE SECRET SHEET"));
    assert_eq!(
        responses[5]["result"]["isError"], false,
        "{:?}",
        responses[5]
    );
    assert!(!responses[5].to_string().contains("NEVER EXPOSE"));
    for name in ["selection.md", "selection.html"] {
        let text = fs::read_to_string(target.path().join(name)).unwrap();
        assert!(text.contains("THIS HEADER") && text.contains("SELECTED row 14"));
        assert!(
            !text.contains("Ignored") && !text.contains("NEVER EXPOSE") && !text.contains("Secret")
        );
    }
    let package = responses[2]["result"]["structuredContent"]["package_path"]
        .as_str()
        .unwrap();
    assert!(responses[2]["result"]["content"][1]["text"]
        .as_str()
        .unwrap()
        .starts_with("package_path: "));
    let mut archive = zip::ZipArchive::new(fs::File::open(package).unwrap()).unwrap();
    let manifest: Value =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["table_row_blocks"], true);
    let parts = manifest["parts"].as_array().unwrap();
    assert!(parts.len() > 1);
    for part in parts {
        let mut text = String::new();
        archive
            .by_name(part["path"].as_str().unwrap())
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.contains("THIS HEADER") && text.contains("SELECTED row"));
        assert!(!text.contains("Ignored") && !text.contains("Secret"));
    }
    let package_result = mcp(&[call(
        "package_read",
        json!({"package":package, "part":"part-0001",
        "with_sources":true, "allow_review":true}),
    )]);
    assert_eq!(
        package_result[0]["result"]["isError"], false,
        "{package_result:?}"
    );
    assert!(package_result[0].to_string().contains("s2-b1"));
    assert!(responses[6]["result"]["structuredContent"]["markdown"]
        .as_str()
        .unwrap()
        .contains("SELECTED row 14"));
}

#[test]
fn legacy_powerpoint_shape_id_resolves_in_presentation_order() {
    let target = tempfile::tempdir().unwrap();
    let path = target.path().join("presentation.pptx");
    package_parts(
        &path,
        &[
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId9"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide9.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide9.xml",
                r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:grpSp><p:sp><p:nvSpPr><p:cNvPr id="77"/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Shape anchor</a:t></a:r></a:p></p:txBody></p:sp></p:grpSp></p:spTree></p:cSld></p:sld>"#,
            ),
        ],
    );
    let replies = mcp(&[call(
        "read_source",
        json!({"path": path, "node": "n_82f0af38bd44793c"}),
    )]);
    let result = &replies[0]["result"];
    assert_eq!(result["isError"], false, "{result}");
    let data = &result["structuredContent"];
    assert_eq!(data["locator"]["slide"], 1);
    assert_eq!(data["locator"]["value"], "77");
    assert_eq!(data["part_uri"], "/ppt/slides/slide9.xml");
    assert_eq!(data["node"]["text"], "Shape anchor");
}
