use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
};

use docredock_rust::{
    cancellation::{was_cancelled, Token},
    workbook_review::{export_workbook_review, WorkbookReviewOptions},
    ContentPolicy, Error,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

fn sheet(rows: &str, tail: &str) -> String {
    format!(
        r#"<worksheet xmlns="{S}" xmlns:r="{R}"><sheetData>{rows}</sheetData>{tail}</worksheet>"#
    )
}

fn text_cell(address: &str, text: &str) -> String {
    format!(r#"<c r="{address}" t="inlineStr"><is><t>{text}</t></is></c>"#)
}

fn rels(links: &[(&str, &str, &str)]) -> String {
    let body: String = links
        .iter()
        .map(|(id, kind, target)| {
            format!(r#"<Relationship Id="{id}" Type="{R}/{kind}" Target="{target}"/>"#)
        })
        .collect();
    format!(r#"<Relationships xmlns="{PKG}">{body}</Relationships>"#)
}

fn write_book(path: &Path, books: &[(&str, bool, String)], additional: &[(&str, Vec<u8>)]) {
    write_book_with_print_area(path, books, additional, "");
}

fn write_book_with_print_area(
    path: &Path,
    books: &[(&str, bool, String)],
    additional: &[(&str, Vec<u8>)],
    defined_names: &str,
) {
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let mut add = |part: &str, bytes: &[u8]| {
        archive
            .start_file(part, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    };
    add(
        "[Content_Types].xml",
        br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
    );
    let mut sheets = String::new();
    let mut links = String::new();
    for (index, (name, hidden, xml)) in books.iter().enumerate() {
        let i = index + 1;
        let state = if *hidden { "hidden" } else { "visible" };
        sheets.push_str(&format!(
            r#"<sheet name="{name}" sheetId="{i}" r:id="s{i}" state="{state}"/>"#
        ));
        links.push_str(&format!(
            r#"<Relationship Id="s{i}" Type="{R}/worksheet" Target="worksheets/sheet{i}.xml"/>"#
        ));
        add(&format!("xl/worksheets/sheet{i}.xml"), xml.as_bytes());
    }
    add(
        "xl/workbook.xml",
        format!(r#"<workbook xmlns="{S}" xmlns:r="{R}"><sheets>{sheets}</sheets>{defined_names}</workbook>"#)
            .as_bytes(),
    );
    add(
        "xl/_rels/workbook.xml.rels",
        format!(r#"<Relationships xmlns="{PKG}">{links}</Relationships>"#).as_bytes(),
    );
    for (part, bytes) in additional {
        add(part, bytes);
    }
    archive.finish().unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

#[test]
fn workbook_review_keeps_every_column_and_full_history_with_stable_source_anchors() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("book.xlsx");
    let target = work.path().join("book.review");
    let mut headers = text_cell("A1", "Condition");
    let mut row = text_cell("A2", "Merged condition &lt;b&gt;");
    for (index, column) in ('C'..='S').enumerate() {
        headers.push_str(&text_cell(
            &format!("{column}1"),
            &format!("Col{:02}", index + 1),
        ));
        row.push_str(&text_cell(
            &format!("{column}2"),
            &format!("V{:02}", index + 1),
        ));
    }
    let data = sheet(
        &format!(
            r#"<row r="1">{headers}</row><row r="2">{row}</row><row r="3">{}</row>"#,
            text_cell("S3", "VAL-03")
        ),
        r#"<mergeCells><mergeCell ref="A2:A3"/></mergeCells>"#,
    );
    let mut history = String::new();
    for row in 1..=40 {
        history.push_str(&format!(
            r#"<row r="{row}">{}</row>"#,
            text_cell(&format!("A{row}"), &format!("note-{row:02}"))
        ));
    }
    write_book(
        &source,
        &[
            ("データ一覧", false, data),
            ("ChAnGeLoG", false, sheet(&history, "")),
            (
                "Notes_Changelog",
                false,
                sheet(
                    &format!(r#"<row r="1">{}</row>"#, text_cell("A1", "NOT-HISTORY")),
                    "",
                ),
            ),
        ],
        &[],
    );
    let bytes = fs::read(&source).unwrap();
    let result =
        export_workbook_review(&source, &target, &WorkbookReviewOptions::default()).unwrap();
    assert_eq!(result.output_path, target);
    assert!(result.bytes_written > 0);
    let markdown = read(&target.join("sheets/001_データ一覧.md"));
    for index in 1..=17 {
        assert!(
            markdown.contains(&format!("Col{index:02}"))
                && markdown.contains(&format!("V{index:02}")),
            "column {index} missing"
        );
    }
    assert!(markdown.contains("A2:A3"));
    assert!(markdown.contains("S3") && markdown.contains("VAL-03"));
    assert!(!markdown.contains("<b>") && !markdown.contains("<table"));
    assert!(markdown.contains("../CHANGELOG.md"));
    let change_log = read(&target.join("CHANGELOG.md"));
    for index in 1..=40 {
        assert!(change_log.contains(&format!("note-{index:02}")));
    }
    assert!(!change_log.contains("NOT-HISTORY"));
    let manifest = json(&target.join("manifest.json"));
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(manifest["sourceSha256"], digest);
    assert!(manifest["convertedAtUtc"]
        .as_str()
        .is_some_and(|time| time.ends_with('Z')));
    assert_eq!(manifest["sheets"][0]["path"], "sheets/001_データ一覧.md");
    let path = read(&target.join("README.md"));
    assert!(path.contains("sheets/001_%E3%83%87"));
    let index = json(&target.join("source-index.json"));
    assert!(index["nodes"].as_array().unwrap().iter().any(|node| {
        node["sourcePart"] == "xl/worksheets/sheet1.xml" && node["cellRange"] == "A2:A3"
    }));
    assert!(read(&target.join("layout.html")).contains("<html"));
    assert!(read(&target.join("conversion-report.json")).contains("not proof"));
    assert_eq!(fs::read(&source).unwrap(), bytes);
}

#[test]
fn workbook_review_applies_visibility_to_text_metadata_and_layout() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("book.xlsx");
    let visible = format!(
        r#"<row r="1">{}<c r="B1"><f>PRIVATE_FORMULA</f><v>22</v></c></row><row r="2" hidden="1">{}</row>"#,
        text_cell("A1", "Visible content"),
        text_cell("A2", "HIDDEN-ROW-SENTINEL")
    );
    let hidden = format!(
        r#"<row r="1">{}</row>"#,
        text_cell("A1", "HIDDEN-SHEET-VALUE")
    );
    let comments = format!(
        r#"<comments xmlns="{S}"><authors><author>PRIVATE-AUTHOR</author></authors><commentList><comment ref="A1" authorId="0"><text><t>PRIVATE-COMMENT</t></text></comment></commentList></comments>"#
    );
    write_book(
        &source,
        &[
            ("Visible", false, sheet(&visible, "")),
            ("HIDDEN-SHEET-NAME", true, sheet(&hidden, "")),
        ],
        &[
            (
                "xl/worksheets/_rels/sheet1.xml.rels",
                rels(&[("c1", "comments", "../comments1.xml")]).into_bytes(),
            ),
            ("xl/comments1.xml", comments.into_bytes()),
        ],
    );

    for policy in [
        ContentPolicy::Visible,
        ContentPolicy::Sanitized,
        ContentPolicy::Complete,
    ] {
        let target = work.path().join(policy.as_str());
        let result = export_workbook_review(
            &source,
            &target,
            &WorkbookReviewOptions {
                content_policy: policy,
                ..Default::default()
            },
        )
        .unwrap();
        let complete = policy == ContentPolicy::Complete;
        let sheet = read(&target.join("sheets/001_Visible.md"));
        assert_eq!(sheet.contains("HIDDEN-ROW-SENTINEL"), complete);
        assert_eq!(sheet.contains("PRIVATE-COMMENT"), complete);
        assert_eq!(sheet.contains("PRIVATE-AUTHOR"), complete);
        assert!(sheet.contains("22"));
        assert!(!sheet.contains(r"PRIVATE\_FORMULA"));
        for name in [
            "README.md",
            "manifest.json",
            "source-index.json",
            "layout.html",
        ] {
            assert_eq!(
                read(&target.join(name)).contains("HIDDEN-SHEET-NAME"),
                complete,
                "{name}"
            );
        }
        assert_eq!(
            read(&target.join("layout.html")).contains("PRIVATE-COMMENT"),
            complete
        );
        assert_eq!(
            result
                .diagnostics
                .iter()
                .any(|entry| entry["code"] == "HiddenContentIncluded"),
            complete
        );
        let count = result.conversion["counts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "comments")
            .unwrap();
        assert_eq!(count["included"], usize::from(complete));
    }
    let chosen = work.path().join("selected");
    export_workbook_review(
        &source,
        &chosen,
        &WorkbookReviewOptions {
            sheets: &["visible".to_owned()],
            show_formulas: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(read(&chosen.join("sheets/001_Visible.md")).contains(r"PRIVATE\_FORMULA"));
    let missing = work.path().join("missing");
    assert!(export_workbook_review(
        &source,
        &missing,
        &WorkbookReviewOptions {
            sheets: &["Unlisted".to_owned()],
            ..Default::default()
        }
    )
    .is_err());
    assert!(!missing.exists());
}

#[test]
fn workbook_review_uses_shared_image_bytes_and_honors_intentional_omission() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("drawings.xlsx");
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(3, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let mut shapes = String::new();
    for (id, title) in [(1, "First picture"), (2, "Second picture")] {
        shapes.push_str(&format!(r#"<xdr:oneCellAnchor><xdr:from><xdr:col>{id}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>0</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:ext cx="190500" cy="190500"/><xdr:pic><xdr:nvPicPr><xdr:cNvPr id="{id}" name="{title}"/><xdr:cNvPicPr/></xdr:nvPicPr><xdr:blipFill><a:blip r:embed="i{id}"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill><xdr:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr></xdr:pic><xdr:clientData/></xdr:oneCellAnchor>"#));
    }
    shapes.push_str(r#"<xdr:oneCellAnchor><xdr:from><xdr:col>3</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>0</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:ext cx="190500" cy="190500"/><xdr:sp><xdr:nvSpPr><xdr:cNvPr id="3" name="Box"/><xdr:cNvSpPr/></xdr:nvSpPr><xdr:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="33CC33"/></a:solidFill></xdr:spPr></xdr:sp><xdr:clientData/></xdr:oneCellAnchor>"#);
    let drawing = format!(
        r#"<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="{R}">{shapes}</xdr:wsDr>"#
    );
    write_book_with_print_area(
        &source,
        &[(
            "Visible",
            false,
            sheet(
                &format!(
                    r#"<row r="1">{}</row><row r="2">{}</row>"#,
                    text_cell("A1", "Title"),
                    text_cell("A2", "Outside print area")
                ),
                r#"<drawing r:id="d1"/>"#,
            ),
        )],
        &[
            (
                "xl/worksheets/_rels/sheet1.xml.rels",
                rels(&[("d1", "drawing", "../drawings/drawing1.xml")]).into_bytes(),
            ),
            ("xl/drawings/drawing1.xml", drawing.into_bytes()),
            (
                "xl/drawings/_rels/drawing1.xml.rels",
                rels(&[
                    ("i1", "image", "../media/a.png"),
                    ("i2", "image", "../media/b.png"),
                ])
                .into_bytes(),
            ),
            ("xl/media/a.png", png.clone()),
            ("xl/media/b.png", png.clone()),
        ],
        r#"<definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Visible!$A$1:$A$1</definedName></definedNames>"#,
    );
    for omit_images in [false, true] {
        let target = work
            .path()
            .join(if omit_images { "omitted" } else { "images" });
        let result = export_workbook_review(
            &source,
            &target,
            &WorkbookReviewOptions {
                omit_images,
                ..Default::default()
            },
        )
        .unwrap();
        let assets = fs::read_dir(target.join("assets"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(assets.len(), usize::from(!omit_images));
        let sheet = read(&target.join("sheets/001_Visible.md"));
        assert!(sheet.contains("First picture") && sheet.contains("Second picture"));
        if let Some(asset) = assets.first() {
            let asset_name = asset.file_name().to_string_lossy().into_owned();
            assert_eq!(sheet.matches(&format!("../assets/{asset_name}")).count(), 2);
            assert_eq!(fs::read(asset.path()).unwrap(), png);
            let html = read(&target.join("layout.html"));
            let (screen, print) = html
                .split_once("<div class=\"source-print-pages\">")
                .unwrap();
            assert!(
                screen.contains("data:image/svg+xml;base64,")
                    && screen.contains("Outside print area")
            );
            assert!(print.contains("Title"));
            assert!(!print.contains("<img") && !print.contains("Outside print area"));
        } else {
            assert!(!sheet.contains("!["));
            assert!(result
                .diagnostics
                .iter()
                .any(|item| item["code"] == "ImageOmitted"));
        }
        assert!(result.conversion["imagesNotWritten"]
            .as_array()
            .unwrap()
            .is_empty());
        let source_index = json(&target.join("source-index.json"));
        let objects = source_index["sourceDrawingObjects"].as_array().unwrap();
        assert_eq!(objects.len(), 3);
        assert_eq!(
            objects
                .iter()
                .filter(|object| object["kind"] == "picture")
                .count(),
            2
        );
        let shape = objects
            .iter()
            .find(|object| object["kind"] == "shape")
            .unwrap();
        assert_eq!(shape["objectId"], "3");
        assert_eq!(shape["width"], 20.0);
        assert!(shape["transform"]["e"]
            .as_f64()
            .is_some_and(|left| left > 0.0));
    }
}

#[test]
fn workbook_review_protects_the_source_and_publishes_directories_exclusively() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("book.xlsx");
    write_book(
        &source,
        &[(
            "Visible",
            false,
            sheet(r#"<row r="1"><c r="A1"><v>5</v></c></row>"#, ""),
        )],
        &[],
    );
    let target = work.path().join("review");
    let cancel = Token::default();
    cancel.cancel();
    assert!(was_cancelled(
        &cancel
            .run(|| export_workbook_review(&source, &target, &WorkbookReviewOptions::default()))
            .unwrap_err()
    ));
    assert!(!target.exists());
    let outcomes = std::thread::scope(|scope| {
        let a = scope
            .spawn(|| export_workbook_review(&source, &target, &WorkbookReviewOptions::default()));
        let b = scope
            .spawn(|| export_workbook_review(&source, &target, &WorkbookReviewOptions::default()));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Err(Error::Exists(_))))
            .count(),
        1
    );
    fs::write(target.join("sentinel"), "keep").unwrap();
    assert!(matches!(
        export_workbook_review(&source, &target, &WorkbookReviewOptions::default()),
        Err(Error::Exists(_))
    ));
    assert_eq!(read(&target.join("sentinel")), "keep");
    let force = WorkbookReviewOptions {
        overwrite: true,
        ..Default::default()
    };
    let bytes = fs::read(&source).unwrap();
    for protected in [&source, &work.path().to_owned()] {
        assert!(export_workbook_review(&source, protected, &force).is_err());
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
    export_workbook_review(&source, &target, &force).unwrap();
    assert!(!target.join("sentinel").exists());
    assert!(target.join("manifest.json").is_file());
    assert!(!fs::read_dir(work.path()).unwrap().flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_dir())
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with(".docredock-review-")
    }));
}

#[test]
fn workbook_review_cli_exports_the_public_bundle_contract() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("book.xlsx");
    write_book(
        &source,
        &[(
            "Sheet",
            false,
            sheet(r#"<row r="1"><c r="A1"><v>5</v></c></row>"#, ""),
        )],
        &[],
    );
    let binary = env!("CARGO_BIN_EXE_docredock-rust");
    let output = std::process::Command::new(binary)
        .arg("export")
        .arg(&source)
        .args(["--split-sheets", "--json", "--no-diagrams"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema"], "docredock.export.v2");
    assert_eq!(report["results"][0]["output_format"], "markdown-review");
    assert_eq!(
        report["results"][0]["conversion"]["outputFormat"],
        "markdown-review"
    );
    assert!(work
        .path()
        .join("book.review/sheets/001_Sheet.md")
        .is_file());

    let invalid = work.path().join("invalid");
    let output = std::process::Command::new(binary)
        .arg("export")
        .arg(&source)
        .args(["--split-sheets", "--format", "html", "--output"])
        .arg(&invalid)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{:?}", output);
    assert!(!invalid.exists());
}
