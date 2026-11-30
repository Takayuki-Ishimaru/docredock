use lopdf::{dictionary, Document as Pdf, Object, Stream};
use std::{fs, io::Write, path::Path, process::Command};

fn export(source: &Path, mode: &str, complete: bool) -> String {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_docredock-rust"));
    cli.arg("export").arg(source).args([
        "--allow-pdf",
        "--output",
        "-",
        "--ocr",
        "off",
        "--visual-inference",
        mode,
    ]);
    if complete {
        cli.args(["--content-policy", "complete"]);
    }
    let result = cli.output().unwrap();
    assert!(
        matches!(result.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn pdf(output: &Path, content: &str) {
    let mut pdf = Pdf::with_version("1.4");
    let pages = pdf.new_object_id();
    let font = pdf.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"
    });
    let contents = pdf.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = pdf.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 620.into(), 560.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        "Contents" => contents,
    });
    pdf.objects.insert(
        pages,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()],
        }),
    );
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    pdf.trailer.set("Root", catalog);
    pdf.save(output).unwrap();
}

#[test]
fn pdf_rotation_stroke_and_arrowhead_keep_existing_visible_labels() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("rotated.pdf");
    pdf(
        &source,
        concat!(
            "q .866025 .5 -.5 .866025 146.13 -125.79 cm\n",
            "BT /F1 12 Tf 100 330 Td (Start) Tj ET\n",
            "BT /F1 12 Tf 500 330 Td (End) Tj ET\n",
            "80 300 100 60 re S 500 300 100 60 re S\n",
            "180 330 m 500 330 l S\n",
            "500 330 m 488 338 l 488 322 l h f\nQ"
        ),
    );
    let safe = export(&source, "safe", false);
    assert!(
        safe.contains("n0[\"Start\"]") && safe.contains("n1[\"End\"]"),
        "{safe}"
    );
    assert!(safe.contains("n0 --> n1"), "{safe}");
    assert!(!export(&source, "native-only", false).contains("mermaid"));
}

#[test]
fn visibly_covering_pdf_ink_still_suppresses_preceding_text() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("covered.pdf");
    pdf(
        &source,
        concat!(
            "BT /F1 12 Tf 100 330 Td (Hidden) Tj ET\n",
            "90 312 100 35 re f\n",
            "BT /F1 12 Tf 100 230 Td (Visible) Tj ET"
        ),
    );
    let visible = export(&source, "safe", false);
    assert!(
        visible.contains("Visible") && !visible.contains("Hidden"),
        "{visible}"
    );
    assert!(export(&source, "safe", true).contains("Hidden"));
}

#[test]
fn reportlab_symbolic_glyph_ink_keeps_visible_text_near_table_rules() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures/Pdf/complex-layout.pdf");
    let text = export(&source, "safe", false);
    assert!(text.contains("PDF-COMPLEX-001"), "{text}");
    for page in 1..=3 {
        assert!(text.contains(&format!("## Page {page}\n")), "{text}");
    }
}

#[test]
fn word_textboxes_use_one_active_branch_and_inherit_anchor_visibility() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("textboxes.docx");
    let mut archive = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    let textbox = |text: &str, style: &str| {
        format!(
            r#"<w:pict><v:group style="{style}"><v:shape><v:textbox><w:txbxContent>
                <w:p><w:r><w:t>{text}</w:t></w:r></w:p>
            </w:txbxContent></v:textbox></v:shape></v:group></w:pict>"#
        )
    };
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
        xmlns:v="urn:schemas-microsoft-com:vml"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <w:body><w:p><w:r><w:t>Anchor paragraph</w:t></w:r>
          <w:r><mc:AlternateContent>
            <mc:Choice Requires="wps">{}</mc:Choice>
            <mc:Fallback>{}{}</mc:Fallback>
          </mc:AlternateContent></w:r>
          <w:r><w:rPr><w:vanish/></w:rPr>{}</w:r>
          <w:r>{}</w:r>
          <w:r><w:drawing><wp:anchor><wp:extent cx="100" cy="100"/>
           <wp:docPr id="3" hidden="1"/><wps:wsp><a:cNvPr id="3"/>
           <wps:spPr><a:xfrm><a:off x="300" y="0"/><a:ext cx="100" cy="60"/></a:xfrm></wps:spPr>
           <wps:txbx><w:txbxContent>
             <w:p><w:r><w:t>Hidden DrawingML box</w:t></w:r></w:p>
           </w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></w:r>
          <w:r><w:drawing>
           <a:sp><a:cNvPr id="4"/><a:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="60"/></a:xfrm></a:spPr><w:r><w:t>Visible diagram node</w:t></w:r></a:sp>
           <a:cxnSp><a:stCxn id="4"/><a:endCxn id="3"/></a:cxnSp>
          </w:drawing></w:r>
          <w:del><w:r>{}</w:r></w:del>
        </w:p><w:p><w:r><w:t>Following paragraph</w:t></w:r></w:p></w:body></w:document>"#,
        textbox("Selected box", ""),
        textbox("Selected box", ""),
        textbox("Inactive fallback", ""),
        textbox("Hidden Word run", ""),
        textbox(
            "Hidden VML group",
            "visibility:hidden!important;visibility:visible"
        ),
        textbox("Deleted box", ""),
    );
    for (name, contents) in [
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
        ),
        ("word/document.xml", document.as_str()),
    ] {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(contents.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
    let visible = export(&source, "native-only", false);
    assert!(
        visible.contains("Anchor paragraph\n\nSelected box\n\n<del>Deleted box</del>\n\nFollowing paragraph"),
        "{visible}"
    );
    let complete = export(&source, "native-only", true);
    assert!(!visible.contains("flowchart"), "{visible}");
    assert!(complete.contains("n1 --> n0"), "{complete}");
    for result in [&visible, &complete] {
        assert_eq!(result.matches("Selected box").count(), 1, "{result}");
        assert!(!result.contains("Inactive fallback"), "{result}");
        assert_eq!(result.matches("<del>Deleted box</del>").count(), 1, "{result}");
    }
    for hidden in [
        "Hidden Word run",
        "Hidden VML group",
        "Hidden DrawingML box",
    ] {
        assert!(!visible.contains(hidden), "{visible}");
        assert!(complete.contains(hidden), "{complete}");
    }
}

#[test]
fn explicit_word_connector_never_guesses_through_ambiguous_native_aliases() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("diagram.docx");
    let mut package = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    package
        .start_file(
            "[Content_Types].xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    package
        .write_all(
            br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
        )
        .unwrap();
    package
        .start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    package.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
       xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
      <w:body><w:p><w:r><w:drawing>
        <a:sp><a:cNvPr id="2"/><a:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="70"/></a:xfrm></a:spPr><w:r><w:t>Left</w:t></w:r></a:sp>
        <a:sp><a:cNvPr id="3"/><a:spPr><a:xfrm><a:off x="500" y="0"/><a:ext cx="100" cy="70"/></a:xfrm></a:spPr><w:r><w:t>Right</w:t></w:r></a:sp>
        <a:sp><a:cNvPr id="2"/><a:spPr><a:xfrm><a:off x="1000" y="0"/><a:ext cx="100" cy="70"/></a:xfrm></a:spPr><w:r><w:t>Unrelated</w:t></w:r></a:sp>
        <wps:wsp><a:cNvPr id="4"/><a:stCxn id="2"/><a:endCxn id="3"/><wps:spPr><a:xfrm><a:off x="100" y="35"/><a:ext cx="400" cy="0"/></a:xfrm><a:prstGeom prst="line"/><a:ln><a:tailEnd type="triangle"/></a:ln></wps:spPr></wps:wsp>
      </w:drawing></w:r></w:p></w:body></w:document>"#).unwrap();
    package.finish().unwrap();
    let result = export(&source, "safe", false);
    assert!(result.contains("VisualConnectorUnresolved"), "{result}");
    assert!(!result.contains("mermaid"));
}

#[test]
fn geometry_free_native_parallel_edges_keep_distinct_labels_in_all_modes() {
    let temp = tempfile::tempdir().unwrap();
    let make_slide = |target: &Path, labels: [&str; 2]| {
        let mut shapes = String::new();
        for (id, text, x) in [(2, "Review", 0), (3, "Decision", 240)] {
            shapes.push_str(&format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}"/></p:nvSpPr>
                <p:spPr><a:xfrm><a:off x="{x}" y="0"/><a:ext cx="100" cy="60"/></a:xfrm></p:spPr>
                <p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
            ));
        }
        for (index, label) in labels.into_iter().enumerate() {
            let id = index + 4;
            shapes.push_str(&format!(
                r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="{id}"/><p:cNvCxnSpPr>
                <a:stCxn id="2" idx="0"/><a:endCxn id="3" idx="0"/>
                </p:cNvCxnSpPr></p:nvCxnSpPr><p:spPr/>
                <p:txBody><a:p><a:r><a:t>{label}</a:t></a:r></a:p></p:txBody></p:cxnSp>"#
            ));
        }
        let slide = format!(
            r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
            <p:cSld><p:spTree>{shapes}</p:spTree></p:cSld></p:sld>"#
        );
        let mut package = zip::ZipWriter::new(fs::File::create(target).unwrap());
        for (path, xml) in [
            (
                "[Content_Types].xml",
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
            ),
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
            ),
            ("ppt/slides/slide1.xml", &slide),
        ] {
            package
                .start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            package.write_all(xml.as_bytes()).unwrap();
        }
        package.finish().unwrap();
    };
    let first = temp.path().join("first.pptx");
    let second = temp.path().join("second.pptx");
    make_slide(&first, ["approve", "retry"]);
    make_slide(&second, ["retry", "approve"]);
    let graph = |source: &Path, mode| {
        export(source, mode, false)
            .split("```mermaid\n")
            .nth(1)
            .unwrap()
            .to_owned()
    };
    for mode in ["native-only", "safe", "balanced"] {
        let diagram = graph(&first, mode);
        assert!(diagram.contains("n0 -->|approve| n1"), "{diagram}");
        assert!(diagram.contains("n0 -->|retry| n1"), "{diagram}");
        assert_eq!(diagram.matches(" -->").count(), 2);
        assert_eq!(diagram, graph(&second, mode));
    }
}

fn benchmark_sequence(format: &str, file: &str) -> String {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/DocRedock.Tests/Fixtures")
        .join(format)
        .join(file);
    let markdown = export(&source, "safe", false);
    markdown
        .split("```mermaid\nsequenceDiagram\n")
        .nth(1)
        .unwrap_or_else(|| panic!("no sequence diagram in {source:?}: {markdown}"))
        .split("\n```")
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn excel_oidc_sequence_keeps_messages_frames_and_arrow_kinds() {
    let mermaid = benchmark_sequence("Xlsx", "diagram-sequence-oidc.xlsx");
    assert_eq!(mermaid.matches("participant ").count(), 8, "{mermaid}");
    assert_eq!(
        mermaid
            .lines()
            .filter(|line| line.contains(">>") || line.contains(")P"))
            .count(),
        37,
        "{mermaid}"
    );
    assert_eq!(mermaid.matches("-)").count(), 2, "{mermaid}");
    assert_eq!(mermaid.matches("-->>").count(), 16, "{mermaid}");
    assert_eq!(
        mermaid.lines().filter(|line| line.trim() == "end").count(),
        4,
        "{mermaid}"
    );
    for text in ["alt ", "opt ", "loop ", "else スコープ不足"] {
        assert!(mermaid.contains(text), "{mermaid}");
    }
}

#[test]
fn powerpoint_oidc_sequence_keeps_participant_and_message_order() {
    let mermaid = benchmark_sequence("Pptx/DiagramBenchmark", "d3_oidc.pptx");
    assert_eq!(mermaid.matches("participant ").count(), 8, "{mermaid}");
    assert_eq!(
        mermaid
            .lines()
            .filter(|line| line.contains(">>") || line.contains(")P"))
            .count(),
        37,
        "{mermaid}"
    );
    for text in [
        "alt 未ログイン",
        "else ログイン済み",
        "opt 同意が未取得",
        "loop データ取得を最大3回繰り返す",
        "P4-)P8: 認可イベントを記録",
    ] {
        assert!(mermaid.contains(text), "{mermaid}");
    }
}
