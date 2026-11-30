use base64::{engine::general_purpose::STANDARD, Engine};
use docredock_rust::{
    html::{export_html, export_html_to_with_options, Layout},
    word_revisions::RevisionMode,
    ReadOptions,
};
use std::{fs, io::Write, path::Path};

fn package(path: &Path, parts: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for &(name, data) in parts {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn word_source_html_keeps_page_geometry_and_merges_without_hidden_runs() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("layout.docx");
    let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/><w:color w:val="0023E7"/></w:rPr><w:t>確認 &lt;script&gt;</w:t></w:r>
<w:r><w:rPr><w:vanish/></w:rPr><w:t>HIDDEN_FIXTURE_TEXT</w:t></w:r>
<w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="0"/></w:r></w:p>
<w:tbl><w:tblGrid><w:gridCol w:w="1800"/><w:gridCol w:w="2200"/></w:tblGrid>
<w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Merged title</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
</w:body></w:document>"#;
    package(&file, &[("word/document.xml", document)]);
    let exported = export_html(&file, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(exported.output_path).unwrap();
    assert!(html.contains("colspan=\"2\""), "{html}");
    assert!(html.to_ascii_lowercase().contains("0023e7"), "{html}");
    assert!(html.contains("確認 &lt;script&gt;"));
    assert!(html.contains("Merged title"));
    assert!(!html.contains("HIDDEN_FIXTURE_TEXT") && !html.contains("<script>"));
    assert!(
        (html.contains("816") || html.contains("612") || html.contains("8.5"))
            && (html.contains("1056") || html.contains("792") || html.contains("11in")),
        "{html}"
    );
}

#[test]
fn word_source_html_preserves_multi_column_page_and_source_order() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("columns.docx");
    let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:r><w:t>Left &amp; center</w:t><w:br w:type="column"/><w:t>Right</w:t><w:br w:type="page"/><w:t>Second page</w:t></w:r>
<w:r><w:rPr><w:vanish/></w:rPr><w:t>HIDDEN_NEXT_PAGE</w:t></w:r></w:p>
<w:sectPr><w:cols w:num="2" w:space="540" w:sep="1"/></w:sectPr></w:body></w:document>"#;
    package(&file, &[("word/document.xml", document)]);
    let source = export_html(&file, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    let pages: Vec<_> = html.split(r#"<div class="wl-page" "#).skip(1).collect();
    assert_eq!(pages.len(), 2, "{html}");
    let columns: Vec<_> = pages[0]
        .split(r#"<div class="wl-column">"#)
        .skip(1)
        .collect();
    assert_eq!(columns.len(), 2, "{}", pages[0]);
    assert!(columns[0].contains("Left &amp; center"));
    assert!(columns[1].contains("Right"));
    assert!(pages[1].contains("Second page"));
    assert!(!html.contains("HIDDEN_NEXT_PAGE"));
}

#[test]
fn word_source_html_embeds_an_inline_picture_from_the_document_relationship() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
    let destination = tempfile::tempdir().unwrap();
    let source = export_html(&file, destination.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    assert!(html.contains("<img class=\"wl-picture\""));
    assert!(!html.contains("[Word drawing]"));
    let encoded = html
        .split_once("data:image/svg+xml;base64,")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let svg = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
    assert!(svg.contains("data:image/png;base64,"));
}

const WORD_MOVES: &str = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:r><w:t>Before source</w:t></w:r>
  <w:moveFromRangeStart w:id="1" w:name="sentence"/>
  <w:moveFrom w:id="9"><w:r><w:delText>Old sentence</w:delText><w:lastRenderedPageBreak/></w:r></w:moveFrom>
  <w:r><w:t>Untracked text</w:t></w:r>
  <w:moveFromRangeEnd w:id="01"/>
  <w:r><w:t>After source</w:t></w:r>
</w:p>
<w:moveFromRangeStart w:id="2" w:name="paragraph"/>
<w:p><w:pPr><w:pageBreakBefore/><w:rPr><w:moveFrom w:id="10"/></w:rPr></w:pPr>
  <w:moveFrom w:id="11"><w:r><w:delText>Old paragraph</w:delText></w:r></w:moveFrom>
</w:p>
<w:moveFromRangeEnd w:id="2"/>
<w:moveToRangeStart w:id="3" w:name="paragraph"/>
<w:p><w:pPr><w:rPr><w:moveTo w:id="12"/></w:rPr></w:pPr>
  <w:moveTo w:id="13"><w:r><w:t>New paragraph</w:t></w:r></w:moveTo>
  <w:moveToRangeStart w:id="4" w:name="sentence"/>
  <w:moveTo w:id="14"><w:r><w:t>New sentence</w:t></w:r></w:moveTo>
  <w:moveToRangeEnd w:id="4"/>
</w:p>
<w:moveToRangeEnd w:id="3"/>
</w:body></w:document>"#;

#[test]
fn word_source_html_accepts_paired_moves_and_keeps_untracked_runs() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("moves.docx");
    package(&source, &[("word/document.xml", WORD_MOVES)]);
    let result = export_html(&source, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    let mut start = 0;
    for text in [
        "Before source",
        "Untracked text",
        "After source",
        "New paragraph",
        "New sentence",
    ] {
        start += html[start..].find(text).unwrap() + text.len();
    }
    assert_eq!(html.matches(r#"<div class="wl-page" "#).count(), 1);
    assert!(!html.contains("Old sentence") && !html.contains("Old paragraph"));

    let rejected = directory.path().join("reject.html");
    let error = export_html_to_with_options(
        &source,
        &rejected,
        false,
        false,
        Layout::Source,
        &[],
        ReadOptions {
            revisions: RevisionMode::Reject,
            ..ReadOptions::default()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("--revisions reject"));
    assert!(!rejected.exists());
}

#[test]
fn word_source_html_rejects_malformed_moves_and_unsupported_paragraph_merges() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("moves.docx");
    for (from, to) in [
        (r#"<w:moveFromRangeEnd w:id="01"/>"#, ""),
        (r#"w:id="4" w:name="sentence""#, r#"w:id="4" w:name="unpaired""#),
        (r#"w:id="4" w:name="sentence""#, r#"w:id="3" w:name="sentence""#),
        (
            r#"<w:moveFromRangeEnd w:id="2"/>"#,
            r#"<w:moveFromRangeEnd w:id="0"/>"#,
        ),
        (
            r#"<w:delText>Old paragraph</w:delText></w:r></w:moveFrom>"#,
            r#"<w:delText>Old paragraph</w:delText></w:r></w:moveFrom><w:r><w:t>Untracked continuation</w:t></w:r>"#,
        ),
    ] {
        let invalid = WORD_MOVES.replace(from, to);
        package(&source, &[("word/document.xml", &invalid)]);
        assert!(export_html(&source, directory.path(), false, false, Layout::Source).is_err());
        assert!(!directory.path().join("moves.html").exists());
    }
    let destination_only = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
      <w:p><w:moveToRangeStart w:id="2" w:name="missing"/>
      <w:moveTo w:id="3"><w:r><w:t>Missing source</w:t></w:r></w:moveTo>
      <w:moveToRangeEnd w:id="2"/></w:p></w:body></w:document>"#;
    package(&source, &[("word/document.xml", destination_only)]);
    assert!(export_html(&source, directory.path(), false, false, Layout::Source).is_err());
    assert!(!directory.path().join("moves.html").exists());
}

#[test]
fn worksheet_source_html_retains_the_real_workbook_merge_and_column_geometry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/workbook_base.xlsx");
    let destination = tempfile::tempdir().unwrap();
    let source = export_html(&path, destination.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    assert!(
        html.contains("<colgroup") && html.contains("colspan=\"6\""),
        "{html}"
    );
    assert!(html.contains("Financial summary"));
    assert!(html.contains("CANDIDATE_ONE"));
    let structured = export_html(&path, destination.path(), false, true, Layout::Auto).unwrap();
    let structured = fs::read_to_string(structured.output_path).unwrap();
    assert!(structured.contains("Financial summary"));
    assert!(!structured.contains("<colgroup"));
}

#[test]
fn worksheet_source_html_overlays_real_drawing_shapes_on_the_sheet() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Xlsx/schedule-arrows.xlsx");
    let destination = tempfile::tempdir().unwrap();
    let source = export_html(&file, destination.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    assert!(html.contains("sheet-with-drawing"));
    assert!(html.contains("position:absolute;left:0;top:0"));
    let svg = html
        .split_once("data:image/svg+xml;base64,")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let svg = String::from_utf8(STANDARD.decode(svg).unwrap()).unwrap();
    assert!(svg.starts_with("<svg"));
    assert!(svg.contains("246.8") && svg.contains("56.8"), "{svg}");
    assert!(svg.contains("marker-end"), "{svg}");
}

#[test]
fn worksheet_source_html_uses_the_workbook_epoch_for_number_formats() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("date-system.xlsx");
    let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <workbookPr date1904="1"/><sheets><sheet name="Dates" sheetId="1" r:id="rId1"/></sheets>
        </workbook>"#;
    let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
        <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
        </Relationships>"#;
    let styles = r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <numFmts count="1"><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/></numFmts>
        <cellXfs count="3"><xf/><xf numFmtId="164"/><xf numFmtId="11"/></cellXfs></styleSheet>"#;
    let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetData><row r="1"><c r="A1" s="1"><v>0</v></c>
        <c r="B1" s="2"><v>12345</v></c></row></sheetData></worksheet>"#;
    package(
        &file,
        &[
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", relationships),
            ("xl/styles.xml", styles),
            ("xl/worksheets/sheet1.xml", worksheet),
        ],
    );
    let source = export_html(&file, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    assert!(html.contains(">1904-01-01</td>"), "{html}");
    assert!(html.contains(">1.23E+04</td>"), "{html}");
}

#[test]
fn workbook_object_display_mode_keeps_hidden_drawings_out_of_source_html() {
    let directory = tempfile::tempdir().unwrap();
    let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <workbookPr showObjects="MODE"/><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets>
        </workbook>"#;
    let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
        </Relationships>"#;
    let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <sheetData><row r="1"><c r="A1"><v>42</v></c></row></sheetData>
        <drawing r:id="unavailable"/>
        </worksheet>"#;
    for mode in ["none", "placeholders", "all"] {
        let file = directory.path().join(format!("{mode}.xlsx"));
        package(
            &file,
            &[
                ("xl/workbook.xml", &workbook.replace("MODE", mode)),
                ("xl/_rels/workbook.xml.rels", relationships),
                ("xl/worksheets/sheet1.xml", worksheet),
            ],
        );
        let exported = export_html(&file, directory.path(), false, false, Layout::Source);
        if mode == "all" {
            assert!(exported.is_err());
        } else {
            let html = fs::read_to_string(exported.unwrap().output_path).unwrap();
            assert!(html.contains(">42</td>"));
            assert!(!html.contains("sheet-with-drawing") && !html.contains("data:image"));
        }
    }
}
