use docredock_rust::{
    markdown_render::{render_file, Format, Options},
    read_document, restore,
    roundtrip_export::{export_roundtrip_to, Profile, SidecarForm},
    Block,
};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};

const MARKDOWN: &str = "# Release notes\n\nThis **release** uses &lt;literal&gt; text.\n\n\
    - Alpha\n  - Nested item\n\n1. Ordered item\n\n\
    | Name | Value |\n| --- | --- |\n| Sample | =1+1 |\n\n~~~text\nliteral code\n~~~\n";

#[test]
fn render_writes_readable_native_office_packages_and_pdf() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("notes.md");
    fs::write(&source, MARKDOWN).unwrap();
    for format in [Format::Docx, Format::Pptx, Format::Xlsx, Format::Pdf] {
        let exported = render_file(&source, None, format, false, &Options::default()).unwrap();
        assert_eq!(exported.fidelity, "F3");
        assert_eq!(
            exported.bytes_written,
            fs::metadata(&exported.output_path).unwrap().len()
        );
        let document = read_document(&exported.output_path, format == Format::Pdf).unwrap();
        let content = document
            .sections
            .into_iter()
            .flat_map(|section| section.blocks)
            .map(|block| match block {
                Block::Paragraph(text) => text,
                Block::Table(rows) => rows.into_iter().flatten().collect::<Vec<_>>().join(" "),
                Block::RevisionParagraph(text) => text.into_text(),
                Block::RevisionTable(rows) => rows
                    .into_iter()
                    .flatten()
                    .map(|text| text.into_text())
                    .collect::<Vec<_>>()
                    .join(" "),
                Block::Diagram(diagram) => diagram.mermaid().to_owned(),
                Block::Picture(_) | Block::PptxText(_) | Block::WordBreak(_) => {
                    unreachable!("legacy source inspection emits plain text blocks")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(content.contains("Sample"), "{format:?}: {content}");
        assert!(content.contains("=1+1"), "{format:?}: {content}");
        if format != Format::Xlsx {
            assert!(content.contains("Release notes"), "{format:?}: {content}");
            assert!(content.contains("Nested item"), "{format:?}: {content}");
            assert!(content.contains("literal code"), "{format:?}: {content}");
        } else {
            assert!(!exported.warnings.is_empty());
            let mut book =
                zip::ZipArchive::new(fs::File::open(&exported.output_path).unwrap()).unwrap();
            let mut worksheet = String::new();
            book.by_name("xl/worksheets/sheet1.xml")
                .unwrap()
                .read_to_string(&mut worksheet)
                .unwrap();
            assert!(worksheet.contains("t=\"inlineStr\"") && !worksheet.contains("<f>"));
        }
    }
}

#[test]
fn html_filters_raw_markup_and_links_without_fetching_images() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("preview.md");
    fs::write(
        &source,
        concat!(
            "# Visible &amp; escaped\n\n",
            "[bad](javascript:alert%281%29) [good](https://example.org/path)\n\n",
            "![alt text](https://example.org/tracker.png)\n\n",
            "<script>alert(1)</script>\n\n",
            "~~~html\n<script>literal block</script>\n~~~\n",
        ),
    )
    .unwrap();
    let result = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    assert!(html.contains("<title>Visible &amp; escaped</title>"));
    assert!(html.contains("alt text"));
    assert!(html.contains("href=\"https://example.org/path\""));
    assert!(html.contains("&lt;script&gt;literal block&lt;/script&gt;"));
    for dangerous in ["javascript:", "tracker.png", "<script>", "alert(1)"] {
        assert!(!html.contains(dangerous), "{dangerous}: {html}");
    }
}

#[test]
fn render_never_overwrites_a_source_alias() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("content.md");
    let destination = scratch.path().join("document.docx");
    fs::write(&source, MARKDOWN).unwrap();
    fs::hard_link(&source, &destination).unwrap();
    assert!(render_file(
        &source,
        Some(&destination),
        Format::Docx,
        true,
        &Options::default()
    )
    .is_err());
    assert_eq!(fs::read_to_string(&source).unwrap(), MARKDOWN);
    assert_eq!(fs::read_to_string(&destination).unwrap(), MARKDOWN);
}

fn member(path: &Path, name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut bytes = Vec::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

fn patch_member(path: &Path, name: &str, update: impl FnOnce(String) -> String) {
    let old = fs::read(path).unwrap();
    let mut archive = zip::ZipArchive::new(Cursor::new(&old)).unwrap();
    let mut output = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut update = Some(update);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap().as_ref() == name {
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            output
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            output
                .write_all(update.take().unwrap()(text).as_bytes())
                .unwrap();
        } else {
            output.raw_copy_file(entry).unwrap();
        }
    }
    assert!(update.is_none());
    fs::write(path, output.finish().unwrap().into_inner()).unwrap();
}

#[test]
fn templates_preserve_independent_office_package_parts() {
    let scratch = tempfile::tempdir().unwrap();
    let template_source = scratch.path().join("template.md");
    fs::write(&template_source, "# Old title\n\nLegacy instructions.\n").unwrap();
    let source = scratch.path().join("content.md");
    fs::write(&source, "# New title\n\nNew document content.\n").unwrap();
    for (format, primary, preserved) in [
        (Format::Docx, "word/document.xml", "word/styles.xml"),
        (
            Format::Pptx,
            "ppt/slides/slide1.xml",
            "ppt/theme/theme1.xml",
        ),
        (Format::Xlsx, "xl/worksheets/sheet1.xml", "xl/workbook.xml"),
    ] {
        let template = render_file(&template_source, None, format, false, &Options::default())
            .unwrap()
            .output_path;
        let original = fs::read(&template).unwrap();
        let kept = member(&template, preserved);
        let options = Options {
            template_path: Some(&template),
            ..Options::default()
        };
        let merged = render_file(&source, None, format, false, &options).unwrap();
        assert_eq!(merged.fidelity, "F2");
        assert_eq!(member(&merged.output_path, preserved), kept);
        let changed = String::from_utf8(member(&merged.output_path, primary)).unwrap();
        assert!(
            changed.contains("New document content.") && !changed.contains("Legacy instructions.")
        );
        let exported = read_document(&merged.output_path, false).unwrap();
        assert!(format!("{:?}", exported.sections).contains("New document content."));
        assert_eq!(fs::read(&template).unwrap(), original);
        assert!(render_file(&source, Some(&template), format, true, &options).is_err());
    }
}

#[test]
fn a_template_with_external_relationships_is_refused_before_publication() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("sample.md");
    fs::write(&source, "# Safe template\n").unwrap();
    let template = render_file(&source, None, Format::Docx, false, &Options::default())
        .unwrap()
        .output_path;
    let archive = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&template)
        .unwrap();
    let mut archive = zip::ZipWriter::new_append(archive).unwrap();
    archive
        .start_file(
            "word/_rels/other.xml.rels",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    archive.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="external" Type="urn:test" Target="https://example.org/" TargetMode="External"/></Relationships>"#).unwrap();
    archive.finish().unwrap();
    let output = scratch.path().join("rejected.docx");
    let options = Options {
        template_path: Some(&template),
        ..Options::default()
    };
    assert!(render_file(&source, Some(&output), Format::Docx, false, &options).is_err());
    assert!(!output.exists());
}

#[test]
fn pptx_templates_preserve_hidden_slides_and_update_the_first_visible_slide() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("input.md");
    let template_source = scratch.path().join("slideshow.md");
    let mut content = String::from("# Old presentation\n\n");
    for index in 0..20 {
        content.push_str(&format!("Existing line {index}.\n\n"));
    }
    fs::write(&template_source, content).unwrap();
    let template = render_file(
        &template_source,
        None,
        Format::Pptx,
        false,
        &Options::default(),
    )
    .unwrap()
    .output_path;
    let first_part = "ppt/slides/slide1.xml";
    let second_part = "ppt/slides/slide2.xml";
    patch_member(&template, first_part, |text| {
        text.replacen("<p:sld ", "<p:sld show=\"0\" ", 1)
    });
    let hidden = member(&template, first_part);
    fs::write(
        &source,
        "# New presentation\n\nNew text for the visible slide.\n",
    )
    .unwrap();
    let options = Options {
        template_path: Some(&template),
        ..Options::default()
    };
    let result = render_file(&source, None, Format::Pptx, false, &options).unwrap();
    assert_eq!(member(&result.output_path, first_part), hidden);
    let new_visible = String::from_utf8(member(&result.output_path, second_part)).unwrap();
    assert!(new_visible.contains("New text for the visible slide."));
}

#[test]
fn pptx_templates_fill_visible_slides_then_add_slides_with_the_template_layout() {
    let scratch = tempfile::tempdir().unwrap();
    let template_source = scratch.path().join("short.md");
    let source = scratch.path().join("long.md");
    let document = |label: &str, lines: usize| {
        let mut text = format!("# {label}\n\n");
        for index in 0..lines {
            text.push_str(&format!("{label} line {index:02}.\n\n"));
        }
        text
    };
    fs::write(&template_source, document("Template", 31)).unwrap();
    fs::write(&source, document("Rendered", 47)).unwrap();
    let template = render_file(
        &template_source,
        None,
        Format::Pptx,
        false,
        &Options::default(),
    )
    .unwrap()
    .output_path;
    patch_member(&template, "ppt/slides/slide2.xml", |xml| {
        xml.replacen("<p:sld ", "<p:sld show=\"false\" ", 1)
    });
    let before = fs::read(&template).unwrap();
    let options = Options {
        template_path: Some(&template),
        ..Options::default()
    };
    let result = render_file(&source, None, Format::Pptx, false, &options).unwrap();
    assert_eq!(result.fidelity, "F2");
    let output = &result.output_path;
    for part in [
        "ppt/slides/slide2.xml",
        "ppt/theme/theme1.xml",
        "ppt/slideLayouts/slideLayout1.xml",
        "ppt/slides/_rels/slide3.xml.rels",
    ] {
        assert_eq!(member(output, part), member(&template, part), "{part}");
    }
    for (index, expected) in [(1, 0), (3, 14), (4, 28), (5, 46)] {
        let slide =
            String::from_utf8(member(output, &format!("ppt/slides/slide{index}.xml"))).unwrap();
        assert!(
            slide.contains(&format!("Rendered line {expected:02}.")),
            "{slide}"
        );
    }
    let rels = String::from_utf8(member(output, "ppt/slides/_rels/slide5.xml.rels")).unwrap();
    assert!(rels.contains("/ppt/slideLayouts/slideLayout1.xml"));
    let types = String::from_utf8(member(output, "[Content_Types].xml")).unwrap();
    assert!(types.contains("/ppt/slides/slide5.xml"));
    let document = read_document(output, false).unwrap();
    assert_eq!(document.sections.len(), 4);
    assert_eq!(fs::read(&template).unwrap(), before);
}

#[test]
fn oversized_markdown_slide_titles_leave_f2_and_f3_destinations_intact() {
    let scratch = tempfile::tempdir().unwrap();
    let seed = scratch.path().join("template.md");
    fs::write(&seed, "# Template\n\nOriginal text.\n").unwrap();
    let template = render_file(&seed, None, Format::Pptx, false, &Options::default())
        .unwrap()
        .output_path;
    let template_original = fs::read(&template).unwrap();
    let input = scratch.path().join("input.md");
    // Count UTF-8 bytes across differently formatted parts of the same heading.
    let heading = format!("{}**x**", "界".repeat(5_461));
    let body = "Body line.\n\n".repeat(30);
    let maximum = format!("# {heading}\n\n{body}");
    let oversized = format!("# {heading}y\n\n{body}");
    let output = scratch.path().join("output.pptx");
    for template_path in [None, Some(template.as_path())] {
        let options = Options {
            template_path,
            ..Options::default()
        };
        fs::write(&input, &maximum).unwrap();
        render_file(&input, Some(&output), Format::Pptx, true, &options).unwrap();
        let existing = fs::read(&output).unwrap();
        fs::write(&input, &oversized).unwrap();
        let error = render_file(&input, Some(&output), Format::Pptx, true, &options).unwrap_err();
        assert_eq!(error.to_string(), "The render title exceeds 16 KiB.");
        assert_eq!(fs::read(&output).unwrap(), existing);
    }
    assert_eq!(fs::read(&template).unwrap(), template_original);
}

#[test]
fn markdown_local_and_data_images_are_embedded_in_each_format() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let scratch = tempfile::tempdir().unwrap();
    let image = scratch.path().join("sample image.png");
    image::RgbaImage::from_pixel(32, 16, image::Rgba([255, 40, 200, 128]))
        .save(&image)
        .unwrap();
    let caption = "Local &amp; sample";
    let source = scratch.path().join("pictures.md");
    fs::write(
        &source,
        format!(
            "# Images\n\nBefore ![{caption}](sample%20image.png) after.\n\n\
             ![Embedded](data:image/png;base64,{})\n",
            STANDARD.encode(fs::read(image).unwrap())
        ),
    )
    .unwrap();
    let render = |format| render_file(&source, None, format, false, &Options::default()).unwrap();
    let html = fs::read_to_string(render(Format::Html).output_path).unwrap();
    assert!(html.contains("alt=\"Local &amp; sample\""));
    assert_eq!(html.matches("src=\"data:image/png;base64,").count(), 2);
    assert!(!html.contains("sample%20image.png"));
    for (format, folder, part) in [
        (Format::Docx, "word", "word/document.xml"),
        (Format::Pptx, "ppt", "ppt/slides/slide2.xml"),
        (Format::Xlsx, "xl", "xl/drawings/drawing1.xml"),
    ] {
        let output = render(format);
        assert!(
            output.warnings.is_empty(),
            "{format:?}: {:?}",
            output.warnings
        );
        for id in 1..=2 {
            let name = format!("{folder}/media/docredock-image-{id}.png");
            let image = image::load_from_memory(&member(&output.output_path, &name)).unwrap();
            assert_eq!((image.width(), image.height()), (32, 16));
        }
        let graphic = String::from_utf8(member(&output.output_path, part)).unwrap();
        assert!(graphic.contains("r:embed=") && graphic.contains("Local &amp; sample"));
    }
    let pdf = lopdf::Document::load(render(Format::Pdf).output_path).unwrap();
    assert!(pdf.objects.values().any(|object| {
        object
            .as_stream()
            .is_ok_and(|stream| stream.dict.has(b"SMask"))
    }));
    let page = pdf.get_pages()[&1];
    assert!(pdf
        .get_page_content(page)
        .windows(3)
        .any(|part| part == b" Do"));
}

#[test]
fn image_paths_cannot_escape_the_source_folder_or_be_overwritten() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("root");
    fs::create_dir(&root).unwrap();
    let outside = scratch.path().join("outside.png");
    let inside = root.join("inside.png");
    for path in [&outside, &inside] {
        image::RgbImage::from_pixel(2, 2, image::Rgb([5, 15, 30]))
            .save(path)
            .unwrap();
    }
    let source = root.join("pictures.md");
    fs::write(
        &source,
        "![outside](%2e%2e/outside.png) ![inside](inside.png) ![remote](https://example.org/remote.png)",
    )
    .unwrap();
    let output = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    assert!(output
        .warnings
        .iter()
        .any(|warning| warning.contains("alternate text")));
    let html = fs::read_to_string(output.output_path).unwrap();
    assert_eq!(html.matches("src=\"data:image/png;base64,").count(), 1);
    assert!(html.contains("outside ") && html.contains(" remote"));
    let old_image = fs::read(&inside).unwrap();
    let alias = root.join("alias.html");
    fs::hard_link(&inside, &alias).unwrap();
    assert!(render_file(
        &source,
        Some(&alias),
        Format::Html,
        true,
        &Options::default()
    )
    .is_err());
    assert_eq!(fs::read(&inside).unwrap(), old_image);
    assert_eq!(fs::read(&alias).unwrap(), old_image);
}

#[test]
fn local_svg_assets_become_png_and_linked_svg_assets_use_alternate_text() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let scratch = tempfile::tempdir().unwrap();
    fs::write(
        scratch.path().join("icon.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><rect width="32" height="16" fill="blue"/></svg>"#,
    ).unwrap();
    fs::write(
        scratch.path().join("linked.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><image href="https://example.org/pixel.png" width="32" height="16"/></svg>"#,
    ).unwrap();
    let source = scratch.path().join("input.md");
    fs::write(&source, "![Icon](icon.svg) ![Linked diagram](linked.svg)\n").unwrap();
    let rendered = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    let html = fs::read_to_string(rendered.output_path).unwrap();
    let (_, encoded) = html.split_once("data:image/png;base64,").unwrap();
    let png = STANDARD.decode(encoded.split('"').next().unwrap()).unwrap();
    let image = image::load_from_memory(&png).unwrap().into_rgba8();
    assert_eq!(image.dimensions(), (32, 16));
    assert_eq!(image.get_pixel(8, 8).0, [0, 0, 255, 255]);
    assert_eq!(html.matches("<img").count(), 1);
    assert!(html.contains("Linked diagram"));
    assert!(!html.contains("example.org"));
    assert!(!rendered.warnings.is_empty());
}

#[test]
fn xlsx_template_images_extend_the_existing_drawing_and_preserve_its_media() {
    let scratch = tempfile::tempdir().unwrap();
    let template_source = scratch.path().join("template.md");
    let source = scratch.path().join("input.md");
    for (name, color) in [("old", [255, 0, 0]), ("new", [0, 255, 0])] {
        image::RgbImage::from_pixel(4, 3, image::Rgb(color))
            .save(scratch.path().join(format!("{name}.png")))
            .unwrap();
    }
    fs::write(&template_source, "![Original](old.png)\n").unwrap();
    fs::write(&source, "![Generated](new.png)\n").unwrap();
    let template = render_file(
        &template_source,
        None,
        Format::Xlsx,
        false,
        &Options::default(),
    )
    .unwrap()
    .output_path;
    let result = render_file(
        &source,
        None,
        Format::Xlsx,
        false,
        &Options {
            template_path: Some(&template),
            ..Options::default()
        },
    )
    .unwrap();
    let output = &result.output_path;
    let media = "xl/media/docredock-image-1.png";
    assert_eq!(member(output, media), member(&template, media));
    let drawing = String::from_utf8(member(output, "xl/drawings/drawing1.xml")).unwrap();
    assert!(drawing.contains("Original") && drawing.contains("Generated"));
    let drawing_rels =
        String::from_utf8(member(output, "xl/drawings/_rels/drawing1.xml.rels")).unwrap();
    assert!(drawing_rels.contains("/xl/media/docredock-image-1-1.png"));
}

#[test]
fn xlsx_template_dimensions_follow_new_rows_and_conflicting_merges_are_refused() {
    let scratch = tempfile::tempdir().unwrap();
    let template_source = scratch.path().join("workbook.md");
    fs::write(&template_source, "Only one cell.\n").unwrap();
    let template = render_file(
        &template_source,
        None,
        Format::Xlsx,
        false,
        &Options::default(),
    )
    .unwrap()
    .output_path;
    let part = "xl/worksheets/sheet1.xml";
    patch_member(&template, part, |text| {
        text.replace("<sheetData>", "<dimension ref=\"A1\"/><sheetData>")
    });
    let source = scratch.path().join("input.md");
    fs::write(&source, "| One | Two |\n| --- | --- |\n| Three | Four |\n").unwrap();
    let options = Options {
        template_path: Some(&template),
        ..Options::default()
    };
    let result = render_file(&source, None, Format::Xlsx, false, &options).unwrap();
    let worksheet = String::from_utf8(member(&result.output_path, part)).unwrap();
    assert!(worksheet.contains("<dimension ref=\"A1:B2\"/>"));
    assert!(worksheet.contains("Four"));
    patch_member(&template, part, |text| {
        text.replace(
            "</sheetData>",
            "</sheetData><mergeCells count=\"1\"><mergeCell ref=\"A1:B1\"/></mergeCells>",
        )
    });
    let rejected = scratch.path().join("rejected.xlsx");
    assert!(render_file(&source, Some(&rejected), Format::Xlsx, false, &options).is_err());
    assert!(!rejected.exists());
}

#[test]
fn xlsx_draws_supported_mermaid_and_preserves_other_code_and_list_text() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("input.md");
    fs::write(
        &source,
        "- List item\n\n~~~mermaid\ngraph TD\nA --> B\n~~~\n\n~~~text\nCode\n~~~\n",
    )
    .unwrap();
    let result = render_file(&source, None, Format::Xlsx, false, &Options::default()).unwrap();
    let worksheet =
        String::from_utf8(member(&result.output_path, "xl/worksheets/sheet1.xml")).unwrap();
    assert!(worksheet.contains("List item"));
    assert!(worksheet.contains("Code") && !worksheet.contains("graph TD"));
    let drawing =
        String::from_utf8(member(&result.output_path, "xl/drawings/drawing1.xml")).unwrap();
    assert!(drawing.contains("Mermaid diagram"));
    assert!(result.warnings.is_empty());
}

#[test]
fn html_draws_supported_mermaid_and_keeps_unsupported_diagrams_as_source() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("input.md");
    fs::write(
        &source,
        "~~~mermaid\nsequenceDiagram\nAlice->>Bob: Hello\n~~~\n\n~~~mermaid\nunsupported\n~~~\n",
    )
    .unwrap();
    let result = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    let html = fs::read_to_string(result.output_path).unwrap();
    let (_, image) = html.split_once("data:image/svg+xml;base64,").unwrap();
    let svg =
        String::from_utf8(STANDARD.decode(image.split('"').next().unwrap()).unwrap()).unwrap();
    assert!(svg.starts_with("<svg") && svg.contains("Hello"));
    assert!(html.contains("unsupported"));
    assert!(result
        .warnings
        .iter()
        .any(|warning| warning.contains("source code")));
}

#[test]
fn additional_mermaid_diagrams_render_as_svg_and_raster_media() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("diagrams.md");
    let diagrams = [
        (
            "stateDiagram-v2\n[*] --> Outer\nstate Outer {\n [*] --> Inner\n Inner --> [*]\n}\nOuter --> [*]",
            "state",
        ),
        ("classDiagram\nclass Record {\n +String value\n}\nRecord --> Entry", "class"),
        ("gantt\nTask :start, 2025-02-27, 2d\nNext :after start, 3d", "gantt"),
        ("kanban\n  todo[Todo]\n    task[Review]@{assigned: Mira, ticket: T-1}", "kanban"),
        ("sankey-beta\nInput,Output,20", "sankey"),
        (
            "xychart-beta\nx-axis [A, B]\ny-axis 0 --> 10\nbar [4, 6]\nline [2, 8]",
            "xy-chart",
        ),
        ("block-beta\ncolumns 2\na<[\"Arrow\"]>(x,down) b[B]\na --> b", "block"),
        ("flowchart LR\nA@{shape: card, label: \"`**Queue**`\"} e1@--> B\ne1@{curve: bumpX}\nstyle e1 stroke:red", "flowchart"),
        ("---\nconfig:\n  layout: grid\n---\nflowchart TB\nA@{row: 1, column: 1} --> B@{row: 1, column: 2}\nB --> C@{row: 2, column: 2}", "flowchart"),
        ("flowchart LR\nsubgraph Work [Work unit]\nTask@{shape: folder, label: \"Files\"} --> B\nend\nWork@{view: collapsed}\nStart ----> Task\nWork o--o Done@{shape: paper-tape}", "flowchart"),
        ("mindmap\n  A[\"`**Main**\nTwo lines`\"]\n    Child[Text<BR/>Value]", "mindmap"),
        ("sequenceDiagram\nalt Ready\nA->>+B: Start\nB-->>-A: Done\nelse Pending\nA-)B: Queue\nend", "sequence"),
        ("architecture-beta\nservice api(server)[API]\nservice db(database)[DB]\napi:R --> L:db", "architecture"),
        ("treeView\nworkspace/\n└── main.rs", "tree-view"),
        ("ishikawa\nBuild latency\n  Dependencies\n    Download\n  Tests", "ishikawa"),
        ("venn-beta\nset A\nset B\nunion A,B[\"Shared\"]", "venn"),
        ("C4Context\nPerson(visitor, \"Visitor\")\nSystem(site, \"Site\")\nRel(visitor, site, \"Uses\")", "c4-context"),
        ("treemap-beta\n\"Budget\"\n   \"Equipment\": 2\n   \"Services\": 3", "treemap"),
        ("radar-beta\naxis x,y,z\ncurve first{x:2,y:4,z:3}, second{1,3,4}", "radar"),
        ("swimlane-beta LR\nsubgraph Buyers\nChoose[Choose]\nend\nsubgraph Stock\nReserve[Reserve]\nend\nChoose --> Reserve", "swimlane"),
        ("agentflow TB\nflow Researcher[Research agent]\nSource[Source]@{shape:input}\nTask[Analyse]@{shape:task}\nSource-->Task\nend", "agentflow"),
        ("usecase-beta\nactor Customer\nsystemBoundary \"Portal\"\nLogin(\"Sign in\")\nend\nCustomer --> Login", "usecase"),
        ("eventmodeling\ntf 01 ui Cart\ntf 02 cmd AddItem\ntf 03 evt ItemAdded", "eventmodeling"),
        ("zenuml\n@Actor Client\nClient->API.fetch() {\n return result\n}", "zenuml"),
        ("cynefin-beta\ncomplex\n\"Explore\"\nclear\n\"Repeat\"\ncomplex --> clear", "cynefin"),
        ("wardley-beta\ncomponent Client [0.85,0.1]\ncomponent Store [0.4,0.72] (build)\nClient +> Store\nannotation 1, [0.5,0.5] \"Check\"\nannotations [0.8,0.5]", "wardley"),
    ];
    let input = diagrams
        .iter()
        .map(|(body, _)| format!("~~~mermaid\n{body}\n~~~\n\n"))
        .collect::<String>();
    fs::write(&source, input).unwrap();
    let html = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    assert!(html.warnings.is_empty(), "{:?}", html.warnings);
    let html = fs::read_to_string(html.output_path).unwrap();
    assert!(!html.contains("<script"));
    let images = html
        .split("data:image/svg+xml;base64,")
        .skip(1)
        .collect::<Vec<_>>();
    assert_eq!(images.len(), diagrams.len());
    for (image, (_, kind)) in images.into_iter().zip(diagrams) {
        let svg = STANDARD.decode(image.split('"').next().unwrap()).unwrap();
        let doc = roxmltree::Document::parse(std::str::from_utf8(&svg).unwrap()).unwrap();
        assert_eq!(
            doc.root_element().attribute("data-mermaid-kind"),
            Some(kind)
        );
    }

    let word = render_file(&source, None, Format::Docx, false, &Options::default()).unwrap();
    assert!(word.warnings.is_empty(), "{:?}", word.warnings);
    let mut archive = zip::ZipArchive::new(fs::File::open(word.output_path).unwrap()).unwrap();
    let mut images = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap().starts_with("word/media/") {
            let mut signature = [0; 8];
            std::io::Read::read_exact(&mut entry, &mut signature).unwrap();
            assert_eq!(&signature, b"\x89PNG\r\n\x1a\n");
            images += 1;
        }
    }
    assert_eq!(images, diagrams.len());
}

#[test]
fn venn_fill_is_clipped_to_the_intersection_in_office_output() {
    use std::io::Read;

    let scratch = tempfile::tempdir().unwrap();
    for opacity in [0, 1] {
        let source = scratch.path().join(format!("intersection-{opacity}.md"));
        fs::write(
            &source,
            format!("~~~mermaid\nvenn-beta\nset A\nset B\nunion A,B\nstyle A,B fill:#ff0000,fill-opacity:{opacity}\n~~~\n"),
        ).unwrap();
        let result = render_file(&source, None, Format::Docx, false, &Options::default()).unwrap();
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        let mut archive =
            zip::ZipArchive::new(fs::File::open(result.output_path).unwrap()).unwrap();
        let name = archive
            .file_names()
            .map(Result::unwrap)
            .find(|name| name.starts_with("word/media/"))
            .unwrap()
            .into_owned();
        let mut bytes = Vec::new();
        archive
            .by_name(&name)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        let y = image.height() / 2 - 20;
        let red = |x| {
            let [r, g, b, a] = image.get_pixel(x, y).0;
            r > 240 && g < 20 && b < 20 && a > 240
        };
        assert_eq!(
            red(image.width() / 2),
            opacity == 1,
            "intersection opacity={opacity}"
        );
        assert!(!red(image.width() / 6), "A-only pixel at opacity={opacity}");
        assert!(
            !red(image.width() * 5 / 6),
            "B-only pixel at opacity={opacity}"
        );
    }
}

#[test]
fn an_edited_pdf_requires_opt_in_and_a_verified_control_structure() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source.md");
    fs::write(&source, "The original PDF body.\n").unwrap();
    let original = render_file(&source, None, Format::Pdf, false, &Options::default())
        .unwrap()
        .output_path;
    let original_bytes = fs::read(&original).unwrap();
    let projection = scratch.path().join("roundtrip.md");
    export_roundtrip_to(
        &original,
        &projection,
        true,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    let before = fs::read_to_string(&projection).unwrap();
    assert!(before.contains("The original PDF body."));
    let unchanged = scratch.path().join("unchanged.pdf");
    let restored =
        restore::restore_with_render_fallback(&projection, Some(&unchanged), false).unwrap();
    assert_eq!(restored.fidelity, "F0");
    assert_eq!(fs::read(&unchanged).unwrap(), original_bytes);
    let edited = before.replace("The original PDF body.", "The edited PDF body.");
    fs::write(&projection, &edited).unwrap();
    let output = scratch.path().join("rendered.pdf");
    assert!(restore::restore_auto(&projection, Some(&output), false).is_err());
    assert!(!output.exists());
    assert!(restore::preflight_with_render_fallback(&projection).is_ok());
    assert!(!output.exists());
    let restored =
        restore::restore_with_render_fallback(&projection, Some(&output), false).unwrap();
    assert_eq!(restored.fidelity, "F3");
    let rendered = read_document(&output, true).unwrap();
    let text = format!("{:?}", rendered.sections);
    assert!(text.contains("The edited PDF body."));
    assert!(!text.contains("drmd:"));
    assert_eq!(fs::read(&original).unwrap(), original_bytes);
    let tampered = edited.replace("<!--drmd:partition-end", "<!--drmd:other");
    fs::write(&projection, tampered).unwrap();
    let rejected = scratch.path().join("rejected.pdf");
    assert!(restore::restore_with_render_fallback(&projection, Some(&rejected), false).is_err());
    assert!(!rejected.exists());
}

const STEP_YAML: &str = "---\nconfig:\n  flowchart:\n    stepNumbers: true\n---\n";

fn mermaid_step_numbers_svg(markdown: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("steps.md");
    fs::write(&source, format!("~~~mermaid\n{markdown}~~~\n")).unwrap();
    let rendered = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    assert!(rendered.warnings.is_empty(), "{:?}", rendered.warnings);
    let html = fs::read_to_string(rendered.output_path).unwrap();
    let image = html
        .split("data:image/svg+xml;base64,")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    String::from_utf8(STANDARD.decode(image).unwrap()).unwrap()
}

#[test]
fn mermaid_step_numbers_number_visible_edges_and_keep_labels() {
    let svg = mermaid_step_numbers_svg(&format!(
        "{STEP_YAML}flowchart LR\nA[First] -->|go| B[Second]\nB ~~~ C[Third]\nC --> D[Fourth]\n"
    ));
    assert!(!svg.contains("<script") && !svg.contains("<style"));
    assert_eq!(svg.matches(r#"class="step-number""#).count(), 2, "{svg}");
    let first = svg.find(r#"data-step="1""#).unwrap();
    let second = svg.find(r#"data-step="2""#).unwrap();
    assert!(first < second && !svg.contains(r#"data-step="3""#), "{svg}");
    assert!(svg.contains(">go<"), "{svg}");
    assert!(
        svg.contains(r##"fill="#f8fafc""##) && svg.contains(r##"fill="#0f172a""##),
        "{svg}"
    );
    let document = roxmltree::Document::parse(&svg).unwrap();
    let badge = document
        .descendants()
        .find(|node| node.attribute("data-step") == Some("1"))
        .unwrap();
    let circle = badge
        .children()
        .find(|node| node.has_tag_name("circle"))
        .unwrap();
    let label = document
        .descendants()
        .filter(|node| node.attribute("data-from").is_some())
        .flat_map(|edge| edge.children())
        .find(|node| node.has_tag_name("rect"))
        .unwrap();
    let bottom = circle.attribute("cy").unwrap().parse::<f64>().unwrap()
        + circle.attribute("r").unwrap().parse::<f64>().unwrap();
    let label_top = label.attribute("y").unwrap().parse::<f64>().unwrap();
    assert!(bottom < label_top, "{svg}");
}

#[test]
fn mermaid_step_numbers_stay_absent_when_disabled_or_default() {
    let off = mermaid_step_numbers_svg(
        "---\nconfig:\n  flowchart:\n    stepNumbers: false\n---\nflowchart LR\nA --> B\nB --> C\n",
    );
    let plain = mermaid_step_numbers_svg("flowchart LR\nA --> B\nB --> C\n");
    assert!(!off.contains("step-number") && !plain.contains("step-number"));
    assert_eq!(off, plain);
}

#[test]
fn mermaid_step_numbers_avoid_parallel_badge_node_and_label_overlap() {
    let config = "---\nconfig:\n  flowchart:\n    stepNumbers: true\n    rankSpacing: 0\n    nodeSpacing: 0\n---\n";
    let edges = format!("A --> B\nA -->|again| B\n{}", "A --> B\n".repeat(53));
    let svg = mermaid_step_numbers_svg(&format!("{config}flowchart LR\n{edges}"));
    let document = roxmltree::Document::parse(&svg).unwrap();
    let view_box: Vec<f64> = document
        .root_element()
        .attribute("viewBox")
        .unwrap()
        .split_ascii_whitespace()
        .map(|field| field.parse().unwrap())
        .collect();
    let number = |node: roxmltree::Node, attribute| {
        node.attribute(attribute).unwrap().parse::<f64>().unwrap()
    };
    let badges: Vec<_> = document
        .descendants()
        .filter(|node| node.attribute("class") == Some("step-number"))
        .map(|badge| {
            let circle = badge
                .children()
                .find(|node| node.has_tag_name("circle"))
                .unwrap();
            (
                number(circle, "cx"),
                number(circle, "cy"),
                number(circle, "r"),
            )
        })
        .collect();
    let obstacles: Vec<_> = document
        .descendants()
        .filter(|node| {
            node.attribute("data-node").is_some() || node.attribute("data-from").is_some()
        })
        .flat_map(|item| item.children())
        .filter(|node| node.has_tag_name("rect"))
        .map(|rect| {
            (
                number(rect, "x"),
                number(rect, "y"),
                number(rect, "width"),
                number(rect, "height"),
            )
        })
        .collect();
    assert_eq!(badges.len(), 55);
    assert_eq!(obstacles.len(), 3);
    for (index, &(x, y, radius)) in badges.iter().enumerate() {
        assert!(
            x >= radius && y >= radius && x + radius <= view_box[2] && y + radius <= view_box[3]
        );
        for &(px, py, pr) in &badges[..index] {
            assert!((x - px).hypot(y - py) >= radius + pr, "badges overlap");
        }
        for &(left, top, width, height) in &obstacles {
            assert!(
                x + radius <= left
                    || x - radius >= left + width
                    || y + radius <= top
                    || y - radius >= top + height,
                "badge covers node or edge label"
            );
        }
    }
}

#[test]
fn mermaid_step_numbers_malformed_boolean_falls_back_to_source() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("bad.md");
    fs::write(
        &source,
        "~~~mermaid\n---\nconfig:\n  flowchart:\n    stepNumbers: yes\n---\nflowchart LR\nA --> B\n~~~\n",
    )
    .unwrap();
    let rendered = render_file(&source, None, Format::Html, false, &Options::default()).unwrap();
    let html = fs::read_to_string(rendered.output_path).unwrap();
    assert!(html.contains("flowchart LR"), "{html}");
    assert!(
        rendered
            .warnings
            .iter()
            .any(|warning| warning.contains("source code")),
        "{:?}",
        rendered.warnings
    );
}

#[test]
fn mermaid_step_numbers_skip_collapsed_edges_and_embed_as_raster() {
    let body = "flowchart LR\nsubgraph Work [Work unit]\nTask[Task] --> B[Beta]\nend\nWork@{view: collapsed}\nStart[Start] --> Task\n";
    let svg = mermaid_step_numbers_svg(&format!("{STEP_YAML}{body}"));
    assert_eq!(svg.matches(r#"class="step-number""#).count(), 1, "{svg}");
    assert!(
        svg.contains(r#"data-step="1""#) && !svg.contains(r#"data-step="2""#),
        "{svg}"
    );
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("raster.md");
    fs::write(&source, format!("~~~mermaid\n{STEP_YAML}{body}~~~\n")).unwrap();
    let word = render_file(&source, None, Format::Docx, false, &Options::default()).unwrap();
    assert!(word.warnings.is_empty(), "{:?}", word.warnings);
    let mut archive = zip::ZipArchive::new(fs::File::open(word.output_path).unwrap()).unwrap();
    let mut images = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap().starts_with("word/media/") {
            let mut signature = [0; 8];
            entry.read_exact(&mut signature).unwrap();
            assert_eq!(&signature, b"\x89PNG\r\n\x1a\n");
            images += 1;
        }
    }
    assert_eq!(images, 1);
}
