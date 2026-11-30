use docredock_rust::{export_markdown, read_document, Error, Format};
use lopdf::{
    content::{Content, Operation},
    dictionary, Document, Object, Stream,
};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::Barrier,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const WORD: &str = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:body><w:p><w:r><w:t>日本語の文書</w:t></w:r><w:del><w:r><w:delText>Removed</w:delText></w:r></w:del></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Column</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>Native | export</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:sectPr/></w:body></w:document>"#;
const WORKBOOK: &str = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets><sheet name="売上" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
const WORKSHEET: &str = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Amount</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>部品</t></is></c><c r="B2"><v>25</v></c></row>
<row r="3" hidden="1"><c r="A3" t="inlineStr"><is><t>Hidden</t></is></c></row></sheetData></worksheet>"#;
const SHEET_RELS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet"
 Target="worksheets/sheet1.xml"/></Relationships>"#;
const PRESENTATION: &str = r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<p:sldIdLst><p:sldId id="259" r:id="rId2"/><p:sldId id="258" r:id="rId1"/></p:sldIdLst></p:presentation>"#;
const SLIDE_RELS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>
</Relationships>"#;

fn slide(text: &str) -> String {
    format!(
        r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>
<p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld></p:sld>"#
    )
}

fn package(path: &Path, parts: &[(&str, &str)]) {
    let mut archive = ZipWriter::new(fs::File::create(path).unwrap());
    let compression = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, xml) in parts {
        archive.start_file(*name, compression).unwrap();
        archive.write_all(xml.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
}

fn pdf(path: &Path) {
    pdf_with_pages(path, vec![pdf_text("Native PDF text", 0, 70)]);
}

fn pdf_text(text: &str, rendering_mode: i32, x: i32) -> Vec<Operation> {
    vec![
        Operation::new("BT", vec![]),
        Operation::new("Tr", vec![rendering_mode.into()]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![x.into(), 720.into()]),
        Operation::new("Tj", vec![Object::string_literal(text)]),
        Operation::new("ET", vec![]),
    ]
}

fn pdf_with_pages(path: &Path, contents: Vec<Vec<Operation>>) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let mut pages = Vec::new();
    for operations in contents {
        let content = Content { operations };
        let stream = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => stream,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font }}
        });
        pages.push(Object::Reference(page));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Count" => pages.len() as i64, "Kids" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()]
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    doc.save(path).unwrap();
}

#[test]
fn native_api_converts_office_and_text_pdf() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let target = root.join("converted");

    let word = root.join("検証.docx");
    package(&word, &[("word/document.xml", WORD)]);
    let export = export_markdown(&word, &target, false, false).unwrap();
    assert_eq!(export.format, Format::Docx);
    let markdown = fs::read_to_string(export.output_path).unwrap();
    assert!(markdown.contains("日本語の文書"));
    assert!(markdown.contains("| Native \\| export |"));
    assert!(!markdown.contains("Removed"));

    let sheet = root.join("cells.xlsx");
    package(
        &sheet,
        &[
            ("xl/workbook.xml", WORKBOOK),
            ("xl/_rels/workbook.xml.rels", SHEET_RELS),
            ("xl/worksheets/sheet1.xml", WORKSHEET),
        ],
    );
    let export = export_markdown(&sheet, &target, false, false).unwrap();
    let markdown = fs::read_to_string(export.output_path).unwrap();
    assert_eq!(export.format, Format::Xlsx);
    assert!(markdown.contains("## 売上"));
    assert!(markdown.contains("| 部品 | 25 |"));
    assert!(!markdown.contains("Hidden"));

    let slides = root.join("slides.pptx");
    package(
        &slides,
        &[
            ("ppt/presentation.xml", PRESENTATION),
            ("ppt/_rels/presentation.xml.rels", SLIDE_RELS),
            ("ppt/slides/slide1.xml", &slide("Last page")),
            ("ppt/slides/slide2.xml", &slide("First page")),
        ],
    );
    let export = export_markdown(&slides, &target, false, false).unwrap();
    let markdown = fs::read_to_string(export.output_path).unwrap();
    assert_eq!(export.format, Format::Pptx);
    assert!(markdown.find("First page").unwrap() < markdown.find("Last page").unwrap());

    let paper = root.join("paper.pdf");
    pdf(&paper);
    assert!(matches!(
        read_document(&paper, false),
        Err(Error::Unsupported(_))
    ));
    let export = export_markdown(&paper, &target, true, false).unwrap();
    assert_eq!(export.format, Format::Pdf);
    assert!(fs::read_to_string(export.output_path)
        .unwrap()
        .contains("Native PDF text"));
}

#[test]
fn concurrent_non_overwrite_exports_have_one_winner_and_protect_existing_files() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("race.docx");
    package(&source, &[("word/document.xml", WORD)]);
    let output_dir = directory.path().join("out");
    let barrier = Barrier::new(2);
    let [first, second] = std::thread::scope(|scope| {
        let run = || {
            barrier.wait();
            export_markdown(&source, &output_dir, false, false)
        };
        let first = scope.spawn(run);
        let second = scope.spawn(run);
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let output = output_dir.join("race.md");
    let original = fs::read(&source).unwrap();
    assert!(fs::read_to_string(output).unwrap().contains("日本語の文書"));
    assert_eq!(fs::read(&source).unwrap(), original);

    let linked_output = directory.path().join("race.md");
    fs::hard_link(&source, &linked_output).unwrap();
    assert!(matches!(
        export_markdown(&source, directory.path(), false, true),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(fs::read(linked_output).unwrap(), original);
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn a_bad_document_creates_no_output_directory() {
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("broken.xlsx");
    fs::write(&invalid, b"PK\x03\x04 broken archive").unwrap();
    let bad_output = directory.path().join("untouched");
    assert!(export_markdown(&invalid, &bad_output, false, false).is_err());
    assert!(!bad_output.exists());
}

#[test]
fn unsupported_invisible_pdf_text_does_not_create_a_markdown_file() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("hidden.pdf");
    pdf_with_pages(&input, vec![pdf_text("Invisible", 3, 70)]);
    let output = directory.path().join("converted");
    assert!(matches!(
        export_markdown(&input, &output, true, false),
        Err(Error::Unsupported(_))
    ));
    assert!(!output.exists());
}

#[test]
fn transformed_off_page_pdf_text_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("outside.pdf");
    let mut contents = pdf_text("Outside the page", 0, 70);
    contents.insert(
        0,
        Operation::new(
            "cm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                (-800).into(),
                0.into(),
            ],
        ),
    );
    pdf_with_pages(&input, vec![contents]);
    assert!(matches!(
        read_document(&input, true),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn pdf_crop_and_scoped_clip_omit_hidden_text() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("clipped.pdf");
    let mut contents = pdf_text("Inside_clip", 0, 155);
    contents.extend(pdf_text("Outside_clip", 0, 340));
    contents.splice(
        0..0,
        [
            Operation::new("q", vec![]),
            Operation::new("m", vec![135.into(), 700.into()]),
            Operation::new("l", vec![295.into(), 700.into()]),
            Operation::new("l", vec![295.into(), 760.into()]),
            Operation::new("l", vec![135.into(), 760.into()]),
            Operation::new("h", vec![]),
            Operation::new("W*", vec![]),
            Operation::new("n", vec![]),
        ],
    );
    contents.push(Operation::new("Q", vec![]));
    contents.extend(pdf_text("Outside_former_clip", 0, 340));
    contents.extend(pdf_text("Outside_crop", 0, 5));
    pdf_with_pages(&input, vec![contents]);
    let mut pdf = Document::load(&input).unwrap();
    let page = pdf.get_pages()[&1];
    let parent = pdf
        .get_dictionary(page)
        .unwrap()
        .get(b"Parent")
        .unwrap()
        .as_reference()
        .unwrap();
    pdf.get_object_mut(parent)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "CropBox",
            vec![130.into(), 20.into(), 590.into(), 770.into()],
        );
    pdf.save(&input).unwrap();
    let exported = export_markdown(&input, directory.path(), true, false).unwrap();
    let body = fs::read_to_string(exported.output_path)
        .unwrap()
        .replace("\\_", "_");
    assert!(
        body.contains("Inside_clip") && body.contains("Outside_former_clip"),
        "{body}"
    );
    assert!(
        !body.contains("Outside_clip") && !body.contains("Outside_crop"),
        "{body}"
    );
}

#[test]
fn pdf_hides_text_with_zero_opacity_and_later_opaque_paint() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("occluded.pdf");
    let mut contents = pdf_text("Under_cover", 0, 70);
    contents.extend([
        Operation::new("re", vec![55.into(), 708.into(), 120.into(), 32.into()]),
        Operation::new("f", vec![]),
        Operation::new("q", vec![]),
        Operation::new("gs", vec!["Clear".into()]),
    ]);
    contents.extend(pdf_text("Zero_opacity", 0, 200));
    contents.push(Operation::new("Q", vec![]));
    contents.extend(pdf_text("Still_visible", 0, 320));
    pdf_with_pages(&input, vec![contents]);
    let mut pdf = Document::load(&input).unwrap();
    let page = pdf.get_pages()[&1];
    pdf.get_object_mut(page)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "ExtGState",
            dictionary! { "Clear" => dictionary! { "Type" => "ExtGState", "ca" => 0 } },
        );
    pdf.save(&input).unwrap();
    let exported = export_markdown(&input, directory.path(), true, false).unwrap();
    let body = fs::read_to_string(exported.output_path)
        .unwrap()
        .replace("\\_", "_");
    assert!(body.contains("Still_visible"), "{body}");
    assert!(
        !body.contains("Under_cover") && !body.contains("Zero_opacity"),
        "{body}"
    );
}

#[test]
fn pdf_declines_a_partially_covered_text_run() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("partly-covered.pdf");
    let output = directory.path().join("output");
    let mut contents = pdf_text("Visibly partial", 0, 70);
    contents.extend([
        Operation::new("re", vec![96.into(), 708.into(), 14.into(), 32.into()]),
        Operation::new("f", vec![]),
    ]);
    pdf_with_pages(&input, vec![contents]);
    let error = export_markdown(&input, &output, true, false).unwrap_err();
    assert!(error.to_string().contains("obscure only part"), "{error}");
    assert!(!output.exists());
}

#[test]
fn invalid_pdf_content_tail_never_returns_the_recognized_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("invalid-content.pdf");
    pdf_with_pages(&input, vec![pdf_text("Unverified prefix", 0, 70)]);
    let mut pdf = Document::load(&input).unwrap();
    let page = pdf.get_pages()[&1];
    let stream = pdf.get_page_contents(page)[0];
    let object = pdf.get_object_mut(stream).unwrap().as_stream_mut().unwrap();
    let mut content = object.content.clone();
    content.extend(b"\n[");
    object.set_content(content);
    pdf.save(&input).unwrap();
    assert!(matches!(
        read_document(&input, true),
        Err(Error::InvalidDocument(_))
    ));
}

#[test]
fn pdf_declines_text_with_an_unverifiable_glyph_extent() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("unknown-font.pdf");
    pdf_with_pages(&input, vec![pdf_text("Unknown width", 0, 70)]);
    let mut pdf = Document::load(&input).unwrap();
    let page = pdf.get_pages()[&1];
    let font = pdf.get_page_fonts(page).unwrap()[b"F1".as_slice()];
    let base_font = font.get(b"BaseFont").unwrap().clone();
    for object in pdf.objects.values_mut() {
        if let Object::Dictionary(dictionary) = object {
            if dictionary
                .get(b"BaseFont")
                .is_ok_and(|value| *value == base_font)
            {
                dictionary.set("BaseFont", "UnverifiableFont");
            }
        }
    }
    pdf.save(&input).unwrap();
    let error = read_document(&input, true).unwrap_err();
    assert!(
        error.to_string().contains("bounds cannot be verified"),
        "{error}"
    );
}

#[test]
fn does_not_succeed_with_only_the_text_pages_of_a_mixed_pdf() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("mixed.pdf");
    pdf_with_pages(
        &source,
        vec![
            pdf_text("Text cover", 0, 70),
            vec![
                Operation::new("re", vec![4.into(), 4.into(), 70.into(), 60.into()]),
                Operation::new("f", vec![]),
            ],
        ],
    );
    let output = directory.path().join("out");
    assert!(matches!(
        export_markdown(&source, &output, true, false),
        Err(Error::Unsupported(_))
    ));
    assert!(!output.exists());
}

#[test]
fn cli_and_mcp_use_the_same_native_converter() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("engine.docx");
    package(&source, &[("word/document.xml", WORD)]);
    let binary = env!("CARGO_BIN_EXE_docredock-rust");
    let direct = Command::new(binary)
        .current_dir(directory.path())
        .args(["export", "engine.docx", "--output-dir", "cli", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        direct.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    let report: Value = serde_json::from_slice(&direct.stdout).unwrap();
    assert_eq!(report["export"]["format"], "docx");
    assert_eq!(report["results"][0]["sharing_review"]["deleted_text_included"], true);
    let direct_md = fs::read(directory.path().join("cli/engine.md")).unwrap();
    assert!(std::str::from_utf8(&direct_md).unwrap().contains("<del>Removed</del>"));

    let mut server = Command::new(binary)
        .current_dir(directory.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    server.stdin.take().unwrap().write_all(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":\"hello\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"export_markdown\",",
        "\"arguments\":{\"path\":\"engine.docx\",\"output_dir\":\"mcp\",\"max_chars\":5}}}\n",
    ).as_bytes()).unwrap();
    let reply = server.wait_with_output().unwrap();
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let output = String::from_utf8(reply.stdout).unwrap();
    let responses: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        responses[1]["result"]["tools"][0]["name"],
        "export_markdown"
    );
    assert_eq!(
        responses[2]["result"]["isError"], false,
        "{:?}",
        responses[2]
    );
    assert_eq!(
        responses[2]["result"]["structuredContent"]["preview_truncated"],
        true
    );
    assert_eq!(responses[2]["result"]["structuredContent"]["results"][0]["review_required"], true);
    assert_eq!(
        fs::read(directory.path().join("mcp/engine.md")).unwrap(),
        direct_md
    );
}

#[test]
fn existing_fixtures_expose_native_text_in_all_four_formats() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/DocRedock.Tests/Fixtures");
    let directory = tempfile::tempdir().unwrap();
    for (relative, format, snippets) in [
        (
            "Evaluation/V030/image_nospace.docx",
            Format::Docx,
            &["Caption:", "Editable OLD"][..],
        ),
        (
            "Evaluation/V030/workbook_base.xlsx",
            Format::Xlsx,
            &[
                "Revenue",
                "Candidates",
                "CANDIDATE_ONE",
                "CANDIDATE_TWO",
                "Item",
                "Q1",
                "Q2",
            ][..],
        ),
        (
            "Pptx/schedule-shape-grid-gapped.pptx",
            Format::Pptx,
            &["売上", "次のステップ", "STEP1", "次へ"][..],
        ),
        (
            "Evaluation/V030/onecol.pdf",
            Format::Pdf,
            &[
                "Revenue policy.",
                "Revenue is recognized",
                "when delivery is complete.",
                "Refund policy.",
                "Refunds are accepted",
                "within thirty days.",
            ][..],
        ),
    ] {
        let output = export_markdown(&corpus.join(relative), directory.path(), true, false)
            .unwrap_or_else(|error| panic!("{relative}: {error}"));
        assert_eq!(output.format, format, "{relative}");
        let markdown = fs::read_to_string(output.output_path)
            .unwrap()
            .replace("\\_", "_");
        let mut end = 0;
        for snippet in snippets {
            if format == Format::Pdf {
                end += markdown[end..]
                    .find(snippet)
                    .unwrap_or_else(|| panic!("{relative} is missing {snippet:?} in order"))
                    + snippet.len();
            } else {
                assert!(
                    markdown.contains(snippet),
                    "{relative} is missing {snippet:?}"
                );
            }
        }
    }
}

#[test]
fn existing_visibility_fixtures_keep_hidden_content_out_of_native_export() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/DocRedock.Tests/Fixtures");
    let directory = tempfile::tempdir().unwrap();
    for (relative, visible, hidden) in [
        ("Pdf/layer-off.pdf", "SHOWN_LAYER", "HIDDEN_LAYER"),
        (
            "Pdf/form-bbox-clipped.pdf",
            "VISIBLE_TEXT",
            "CLIPPED_SENTINEL",
        ),
    ] {
        let converted = export_markdown(&corpus.join(relative), directory.path(), true, false)
            .unwrap_or_else(|error| panic!("{relative}: {error}"));
        let markdown = fs::read_to_string(converted.output_path)
            .unwrap()
            .replace("\\_", "_");
        assert!(
            markdown.contains(visible) && !markdown.contains(hidden),
            "{relative}: {markdown}"
        );
        let source = docredock_rust::source::read(
            &corpus.join(relative),
            docredock_rust::source::Selector::Page(1),
            true,
            0,
            2_000,
        )
        .unwrap()
        .data
        .to_string();
        assert!(
            source.contains(visible) && !source.contains(hidden),
            "{relative}: {source}"
        );
    }
    let word = corpus.join("V033Review/spec.docx");
    let result = export_markdown(&word, directory.path(), false, false).unwrap();
    let markdown = fs::read_to_string(result.output_path).unwrap();
    assert!(!markdown.contains("HIDDEN\\_DOCX\\_SECRET"));
    assert!(!markdown.contains("DELETED\\_REVIEW\\_SECRET"));
}
