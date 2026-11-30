use base64::{engine::general_purpose::STANDARD, Engine};
use docredock_rust::html::{export_html, Layout};
use std::{fs, io::Write, path::Path};

fn fixture_html(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Docx")
        .join(name);
    let directory = tempfile::tempdir().unwrap();
    let source = export_html(&path, directory.path(), false, false, Layout::Source).unwrap();
    fs::read_to_string(source.output_path).unwrap()
}

fn floating_svgs(html: &str) -> Vec<String> {
    html.split("<img class=\"wl-floating\"")
        .skip(1)
        .map(|node| {
            let (_, data) = node.split_once("src=\"data:image/svg+xml;base64,").unwrap();
            String::from_utf8(STANDARD.decode(data.split('"').next().unwrap()).unwrap()).unwrap()
        })
        .collect()
}

#[test]
fn word_schedule_keeps_page_cell_and_paragraph_anchors_and_visible_text() {
    let html = fixture_html("schedule-arrows.docx");
    assert!(
        html.contains("left:calc(0pt - var(--wl-left) - var(--wl-column-x,0pt) + 431.700000pt)")
    );
    assert!(html.contains("top:calc(0pt - var(--wl-top) - var(--wl-area-y,0pt) + 68.700000pt)"));
    assert!(html.contains("style=\"left:calc(-2pt + 3.600000pt);top:calc(-2pt + 3.600000pt)"));
    assert!(html.contains("wl-anchor-origin wl-cell-origin"));
    assert!(html.contains("top:auto;margin-top:calc(0pt + 4.000000pt)"));
    let svgs = floating_svgs(&html);
    assert_eq!(svgs.len(), 12);
    assert!(svgs
        .iter()
        .any(|svg| svg.contains("marker-end") && svg.contains("#B42318")));
    assert!(svgs.iter().any(|svg| svg.contains("要件定義</tspan>")));
    assert!(svgs.iter().any(|svg| svg.contains("▲レビュー</tspan>")));
    assert!(svgs
        .iter()
        .any(|svg| svg.contains("戻し</tspan>") && svg.contains("matrix(-1.000000")));
    assert!(svgs.iter().any(|svg| svg.contains("開始</tspan>")));
    assert!(!svgs
        .iter()
        .any(|svg| svg.contains("data-docredock-status=\"unsupported\"")));
}

#[test]
fn word_drawing_canvas_keeps_its_top_bottom_wrap_and_saved_shapes() {
    let html = fixture_html("diagram-canvas-lanes.docx");
    let svgs = floating_svgs(&html);
    assert_eq!(svgs.len(), 1);
    let svg = &svgs[0];
    assert!(svg.matches("<g transform=").count() > 100);
    assert!(svg.contains("<tspan") && svg.contains("<path d="));
    assert!(html.contains("class=\"wl-anchor-origin\" style=\"height:"));
}

#[test]
fn word_docx_keeps_cropped_floating_pictures_in_their_source_paragraph() {
    let html = fixture_html("complex-design-doc.docx");
    let svgs = floating_svgs(&html);
    assert_eq!(svgs.len(), 2);
    assert!(svgs
        .iter()
        .any(|svg| svg.contains("data:image/png;base64,")));
    let legacy = svgs
        .iter()
        .find(|svg| svg.contains("data-docredock-kind=\"word-vml\""))
        .unwrap();
    assert!(legacy.contains("#EAF2F8") && legacy.contains("DRMD") && legacy.contains("DOCX"));
    assert!(html.contains("class=\"wl-anchor-origin\" style=\"float:"));
}

#[test]
fn word_projects_only_supported_drawing_choice_and_omits_hidden_and_deleted_shapes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("visibility.docx");
    let make_shape = |hidden, label| {
        format!(
            r#"<w:drawing><wp:anchor simplePos="1" relativeHeight="7" behindDoc="1" {hidden}>
  <wp:simplePos x="63500" y="127000"/><wp:extent cx="254000" cy="254000"/><wp:docPr id="1"/>
  <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:wsp>
   <wps:spPr><a:prstGeom prst="ellipse"/><a:solidFill><a:srgbClr val="009933"/></a:solidFill></wps:spPr>
   <wps:txbx><w:txbxContent><w:p><w:r><w:t>{label}</w:t></w:r><w:del><w:r><w:t>DELETED_BOX_TEXT</w:t></w:r></w:del>
    <w:r><w:rPr><w:vanish/></w:rPr><w:t>HIDDEN_BOX_TEXT</w:t></w:r></w:p></w:txbxContent></wps:txbx>
  </wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing>"#
        )
    };
    let visible = make_shape("", "VISIBLE_SHAPE");
    let hidden = make_shape("hidden=\"1\"", "HIDDEN_SHAPE");
    let deleted = make_shape("", "DELETED_SHAPE");
    let alternate = make_shape("", "ALTERNATE_SHAPE");
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
      xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
      xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
      xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"
      xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:unknown="urn:unknown"><w:body>
      <w:p><w:r><mc:AlternateContent><mc:Choice Requires="unknown">{alternate}</mc:Choice>
      <mc:Choice Requires="wps">{visible}</mc:Choice><mc:Fallback><w:t>FALLBACK_SHAPE</w:t></mc:Fallback></mc:AlternateContent></w:r>
      <w:r>{hidden}</w:r><w:del><w:r>{deleted}</w:r></w:del><w:r><w:rPr><w:vanish/></w:rPr>{hidden}</w:r></w:p>
      </w:body></w:document>"#
    );
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(document.as_bytes()).unwrap();
    zip.start_file(
        "word/settings.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(br#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="1000"/></w:settings>"#).unwrap();
    zip.finish().unwrap();
    let source = export_html(&path, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    let svgs = floating_svgs(&html);
    assert_eq!(svgs.len(), 1);
    assert!(svgs[0].contains("VISIBLE_SHAPE") && svgs[0].contains("#009933"));
    assert!(
        !svgs[0].contains("HIDDEN_")
            && !svgs[0].contains("DELETED_")
            && !svgs[0].contains("ALTERNATE_")
    );
    assert!(!html.contains("FALLBACK_SHAPE"));
    assert!(html.contains("z-index:-2147483640"));
    assert!(html.contains("--wl-tab-size:50pt"));
}
#[test]
fn word_source_uses_only_the_resolved_internal_theme() {
    use std::io::Write;

    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("theme.docx");
    let create = |target: &str, mode: &str| {
        let mut zip = zip::ZipWriter::new(fs::File::create(&input).unwrap());
        let relationships = format!(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rIdTheme" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme"
             Target="{target}"{mode}/></Relationships>"#
        );
        let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body><w:p><w:r><w:rPr><w:rFonts w:asciiTheme="minorAscii"/></w:rPr>
            <w:t>Themed Word</w:t></w:r></w:p></w:body></w:document>"#;
        let theme = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
            <a:themeElements><a:fontScheme><a:minorFont><a:latin typeface="Linked Typeface"/>
            </a:minorFont></a:fontScheme></a:themeElements></a:theme>"#;
        let decoy = theme.replace("Linked Typeface", "Unlinked Typeface");
        for (path, xml) in [
            ("word/document.xml", document),
            ("word/_rels/document.xml.rels", &relationships),
            ("linked/fonts.xml", theme),
            ("word/theme/theme1.xml", &decoy),
        ] {
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    };
    create("../linked/fonts.xml", "");
    let result = export_html(&input, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    assert!(html.contains("font-family:'Linked Typeface',serif;"));
    assert!(!html.contains("Unlinked Typeface"));
    create(
        "https://example.invalid/word-theme.xml",
        r#" TargetMode="External""#,
    );
    let output = tempfile::tempdir().unwrap();
    let error = match export_html(&input, output.path(), false, false, Layout::Source) {
        Ok(_) => panic!("external theme was treated as an internal OOXML asset"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("external relationship target"),
        "{error}"
    );
}

#[test]
fn word_source_paginates_at_character_grid_and_omits_hidden_text() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("character-grid.docx");
    let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:body><w:p><w:r><w:t>甲乙</w:t></w:r>
      <w:r><w:rPr><w:vanish/></w:rPr><w:t>HIDDEN_GRID</w:t></w:r>
      <w:del><w:r><w:delText>DELETED_GRID</w:delText></w:r></w:del>
      <w:r><w:t>丙丁戊</w:t></w:r></w:p>
      <w:sectPr><w:pgSz w:w="840" w:h="960"/>
      <w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/>
      <w:docGrid w:type="snapToChars" w:charSpace="40960" w:linePitch="480"/></w:sectPr>
      </w:body></w:document>"#;
    let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr><w:sz w:val="22"/></w:rPr></w:style>
      </w:styles>"#;
    let mut zip = zip::ZipWriter::new(fs::File::create(&input).unwrap());
    for (part, xml) in [("word/document.xml", document), ("word/styles.xml", styles)] {
        zip.start_file(part, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
    }
    zip.finish().unwrap();

    let source = export_html(&input, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(source.output_path).unwrap();
    let pages: Vec<_> = html.split("<div class=\"wl-page\" ").skip(1).collect();
    assert_eq!(pages.len(), 2, "{html}");
    assert!(pages[0].contains(">丁<") && !pages[0].contains(">戊<"));
    assert!(pages[1].contains(">戊<"));
    assert_eq!(
        html.matches("width:21pt;white-space:pre;text-align:center;")
            .count(),
        5
    );
    assert!(!html.contains("HIDDEN_GRID") && !html.contains("DELETED_GRID"));
}

#[test]
fn word_paginates_floats_and_table_rows_in_unequal_columns() {
    fn columns(page: &str) -> Vec<&str> {
        page.split("<div class=\"wl-column\" ").skip(1).collect()
    }
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("mixed-column-flow.docx");
    let row = |text, props| {
        format!("<w:tr>{props}<w:tc><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc></w:tr>")
    };
    let rows = [
        row("Header", "<w:trPr><w:tblHeader/></w:trPr>"),
        row("RowOne", ""),
        row("RowTwo", ""),
    ]
    .concat();
    let document = format!(
        r#"
      <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>
      <w:p><w:r><w:drawing><wp:anchor>
        <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
        <wp:extent cx="254000" cy="548640"/><wp:wrapSquare wrapText="right"/><wp:docPr id="1"/>
        <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
          <wps:wsp><wps:spPr><a:prstGeom prst="rect"/></wps:spPr></wps:wsp>
        </a:graphicData></a:graphic>
      </wp:anchor></w:drawing><w:t>Lead</w:t></w:r></w:p>
      <w:p><w:pPr><w:widowControl w:val="off"/></w:pPr><w:r><w:t>甲乙丙丁戊己庚辛壬癸子丑寅卯</w:t></w:r></w:p>
      <w:tbl><w:tblGrid><w:gridCol w:w="1000"/></w:tblGrid>{rows}</w:tbl>
      <w:p><w:r><w:t>Tail</w:t><w:br w:type="column"/><w:t>AfterColumn</w:t>
        <w:lastRenderedPageBreak/><w:t>AfterSaved</w:t></w:r></w:p>
      <w:sectPr><w:pgSz w:w="3700" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/>
        <w:cols w:num="2" w:equalWidth="0"><w:col w:w="1000" w:space="300"/><w:col w:w="2400"/></w:cols>
      </w:sectPr></w:body></w:document>"#
    );
    let mut zip = zip::ZipWriter::new(fs::File::create(&input).unwrap());
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(document.as_bytes()).unwrap();
    zip.finish().unwrap();

    let result = export_html(&input, directory.path(), false, false, Layout::Source).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    let pages: Vec<_> = html.split("<div class=\"wl-page\" ").skip(1).collect();
    assert_eq!(pages.len(), 3, "{html}");
    let first = columns(pages[0]);
    assert_eq!(first.len(), 2, "{html}");
    assert!(first[0].contains("float:left;width:20.000000pt;height:43.200000pt"));
    assert!(first[0].contains(">甲乙丙丁戊己庚辛<") && !first[0].contains("壬"));
    assert!(first[1].contains(">壬癸子丑寅卯<") && first[1].contains(">RowOne<"));
    assert!(first[1].contains(">Header<") && !first[1].contains(">RowTwo<"));
    let second = columns(pages[1]);
    assert_eq!(second.len(), 2, "{html}");
    assert!(second[0].contains(">Header<") && second[0].contains(">RowTwo<"));
    assert!(second[0].contains(">Tail<") && second[1].contains(">AfterColumn<"));
    assert!(pages[2].contains(">AfterSaved<") && !pages[2].contains(">AfterColumn<"));
}
