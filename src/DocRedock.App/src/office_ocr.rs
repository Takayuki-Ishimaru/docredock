//! OCR operates on raster pixels emitted by the native Office source renderer.
use crate::{ocr, office, Block, ContentPolicy, Document, Error, Format, Section};
use base64::{engine::general_purpose::STANDARD, Engine};
use resvg::{tiny_skia, usvg};
use std::time::{Duration, Instant};

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const MAX_IMAGES: usize = 16;
const MAX_RENDERED_PIXELS: u64 = 4_000_000;
const MAX_RENDERED_EDGE: u32 = 3_200;
const MAX_SVG_BYTES: usize = 8 << 20;
const MAX_OUTPUT_BYTES: usize = 8 << 20;
const MAX_OFFICE_OCR_TIME: Duration = Duration::from_secs(240);

/// Appends recognized text to its existing document section without replacing native text.
/// The caller can continue with native text when auto recognition returns an error.
pub fn append_visible_image_ocr(
    bytes: &[u8],
    projection: &mut Document,
    language: &str,
    policy: ContentPolicy,
) -> Result<bool, Error> {
    append_recognized(bytes, projection, policy, |png| {
        ocr::recognize_image_bytes(png, language)
            .map(|lines| lines.into_iter().map(|line| line.text).collect())
    })
}

fn append_recognized(
    bytes: &[u8],
    document: &mut Document,
    policy: ContentPolicy,
    mut recognize: impl FnMut(&[u8]) -> Result<Vec<String>, Error>,
) -> Result<bool, Error> {
    if policy == ContentPolicy::Sanitized {
        return Err(Error::Unsupported(
            "Sanitized export excludes OCR-derived text.",
        ));
    }
    if !matches!(document.format, Format::Docx | Format::Pptx) {
        return Ok(false);
    }
    if document.format == Format::Pptx && document.sections.iter().all(has_native_text) {
        return Ok(false);
    }
    let deadline = Instant::now() + MAX_OFFICE_OCR_TIME;
    let (archive, format) = crate::open_office(bytes)?;
    if document.format != format {
        return Err(Error::InvalidInput(
            "The Office OCR source does not match its document projection.",
        ));
    }

    let mut staged = Vec::new();
    let mut total = 0usize;
    let mut ocr_image = |section, block, png: &[u8]| -> Result<(), Error> {
        crate::cancellation::checkpoint()?;
        if Instant::now() >= deadline {
            return Err(Error::Unsupported("Office OCR exceeded its time limit."));
        }
        let lines = recognize(png)?;
        crate::cancellation::checkpoint()?;
        if Instant::now() >= deadline {
            return Err(Error::Unsupported("Office OCR exceeded its time limit."));
        }
        let mut text = String::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let added = line.len().saturating_add(usize::from(!text.is_empty()));
            if added > MAX_OUTPUT_BYTES.saturating_sub(total) {
                return Err(Error::Unsupported(
                    "Office OCR text exceeds the document output limit.",
                ));
            }
            total += added;
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
        if !text.is_empty() {
            staged.push((section, block, text));
        }
        Ok(())
    };

    match format {
        Format::Docx => {
            let pictures =
                document
                    .sections
                    .iter()
                    .enumerate()
                    .flat_map(|(section, value)| {
                        value.blocks.iter().enumerate().filter_map(
                            move |(index, block)| match block {
                                Block::Picture(picture) => {
                                    picture.ocr_pixels().map(|pixels| (section, index, pixels))
                                }
                                _ => None,
                            },
                        )
                    });
            for (section, index, pixels) in pictures.take(MAX_IMAGES) {
                ocr_image(section, Some(index), pixels)?;
            }
        }
        Format::Pptx => {
            let slides = office::slide_layouts(archive).map_err(Error::InvalidDocument)?;
            let mut rendered = 0;
            for slide in slides {
                // Render the entire image-only slide so its viewport, rotation and occlusion
                // determine what the OCR engine sees. Keep mixed slides' native text intact.
                let title = format!("Slide {}", slide.slide_number);
                if let Some(index) = document.sections.iter().position(|section| {
                    section.title.as_ref() == Some(&title) && !has_native_text(section)
                }) {
                    if let Some(pixels) = rendered_picture_png(&slide.svg, true) {
                        ocr_image(index, None, &pixels)?;
                        rendered += 1;
                        if rendered == MAX_IMAGES {
                            break;
                        }
                    }
                }
            }
        }
        Format::Xlsx | Format::Pdf => return Ok(false),
    }

    if staged.is_empty() {
        return Ok(false);
    }
    for (section, block, text) in staged {
        let blocks = &mut document.sections[section].blocks;
        if let Some(block) = block {
            if let Block::Picture(picture) = &mut blocks[block] {
                picture.set_recognized_text(text);
            }
        } else {
            blocks.push(Block::Paragraph(text));
        }
    }
    Ok(true)
}

fn has_native_text(section: &Section) -> bool {
    section.blocks.iter().any(|block| match block {
        Block::Paragraph(text) => !text.trim().is_empty(),
        Block::Table(rows) => rows.iter().flatten().any(|text| !text.trim().is_empty()),
        Block::RevisionParagraph(text) => !text.is_blank(),
        Block::RevisionTable(rows) => rows.iter().flatten().any(|text| !text.is_blank()),
        Block::WordBreak(_) => false,
        Block::Picture(_) => false,
        _ => true,
    })
}

pub(crate) fn word_picture_tags(html: &str) -> impl Iterator<Item = (usize, bool, &str)> {
    // The position marker is emitted only for an actual primary Word picture. It identifies
    // the exact drawing element that produced the visible SVG, even with repeated docPr IDs.
    html.split("<div class=\"wl-page").skip(1).flat_map(|page| {
        let clipped = page.contains("overflow:hidden") || page.contains("display:none");
        let page_style = page
            .split_once('>')
            .and_then(|(opening, _)| attribute(opening, "style"));
        let mut floats = page.match_indices("<img class=\"wl-floating\"");
        let first_float = floats.next().map(|(offset, _)| offset);
        let flow_anchor = first_float.filter(|&offset| {
            floats.next().is_none()
                && !page.contains("<div class=\"wl-columns")
                && page[..offset].ends_with("<span class=\"wl-anchor-origin\">")
                && page[offset..]
                    .split_once('>')
                    .and_then(|(tag, _)| attribute(tag, "style"))
                    .zip(page_style)
                    .is_some_and(|(style, page)| safe_foreground_anchor(style, page))
        });
        // A floating image with a block origin and nonnegative offset begins at or below
        // its normal-flow origin. An inline image in a finished earlier paragraph cannot
        // overlap it. Unknown positions and concurrent floats suppress isolated assets.
        let finished_before_anchor = flow_anchor.and_then(|offset| page[..offset].rfind("</p>"));
        page.match_indices("<img ")
            .filter_map(move |(position, _)| {
                if clipped {
                    return None;
                }
                let rest = &page[position + "<img ".len()..];
                let (tag, _) = rest.split_once('>')?;
                let source = attribute(tag, "data-docredock-picture")?.parse().ok()?;
                let style = attribute(tag, "style")?;
                let page_style = page_style?;
                let can_recognize = match attribute(tag, "class")? {
                    "wl-picture"
                        if first_float.is_none()
                            || finished_before_anchor.is_some_and(|end| position < end) =>
                    {
                        if points(css_property(style, "width")?)?
                            > points(css_property(page_style, "--wl-text-width")?)?
                        {
                            return None;
                        }
                        first_float.is_none()
                    }
                    "wl-floating" if flow_anchor == Some(position) => true,
                    _ => return None,
                };
                let data = attribute(tag, "src")?.strip_prefix("data:image/svg+xml;base64,")?;
                (data.len() <= MAX_SVG_BYTES / 3 * 4).then_some((source, can_recognize, data))
            })
    })
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (_, tail) = tag.split_once(&format!("{name}=\""))?;
    tail.split_once('"').map(|(value, _)| value)
}

fn css_property<'a>(style: &'a str, name: &str) -> Option<&'a str> {
    style.split(';').find_map(|entry| {
        let (key, value) = entry.split_once(':')?;
        (key == name).then_some(value)
    })
}

fn points(value: &str) -> Option<f64> {
    value
        .strip_suffix("pt")?
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite() && *number >= 0.0)
}

fn offset(value: &str) -> Option<f64> {
    points(value).or_else(|| points(value.strip_prefix("calc(0pt + ")?.strip_suffix(')')?))
}

fn safe_foreground_anchor(style: &str, page: &str) -> bool {
    fn bounds(style: &str, page: &str) -> Option<bool> {
        let position = |property| offset(css_property(style, property)?);
        let width = points(css_property(style, "width")?)?;
        let height = points(css_property(style, "height")?)?;
        let page_width = points(css_property(page, "--wl-text-width")?)?;
        let page_height = points(css_property(page, "--wl-text-height")?)?;
        let layer = css_property(style, "z-index")?.parse::<i64>().ok()?;
        Some(
            layer > 0
                && width > 0.0
                && height > 0.0
                && css_property(style, "top")? == "auto"
                && position("left")? + width <= page_width
                && position("margin-top")? + height <= page_height,
        )
    }
    bounds(style, page).unwrap_or(false)
}

pub(crate) fn rasterize_word_picture(data: &str) -> Option<Vec<u8>> {
    let svg = STANDARD.decode(data).ok()?;
    rendered_picture_png(std::str::from_utf8(&svg).ok()?, false)
}

fn rendered_picture_png(svg: &str, white_background: bool) -> Option<Vec<u8>> {
    if svg.len() > MAX_SVG_BYTES {
        return None;
    }
    let document = roxmltree::Document::parse_with_options(
        svg,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 60_000,
            entity_resolver: None,
        },
    )
    .ok()?;
    if !document.root_element().has_tag_name((SVG_NAMESPACE, "svg")) {
        return None;
    }
    let mut pictures = document
        .descendants()
        .filter(|node| node.has_tag_name((SVG_NAMESPACE, "image")))
        .peekable();
    pictures.peek()?;
    if pictures.any(|node| {
        node.attribute("data-docredock-kind") != Some("picture")
            || !node
                .attribute("href")
                .is_some_and(|value| value.starts_with("data:image/png;base64,"))
    }) {
        return None;
    }

    let resvg_options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            ..usvg::ImageHrefResolver::default()
        },
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(svg, &resvg_options).ok()?;
    let size = tree.size();
    let (width, height) = (f64::from(size.width()), f64::from(size.height()));
    let scale = 3.0_f64
        .min(f64::from(MAX_RENDERED_EDGE) / width.max(height))
        .min((MAX_RENDERED_PIXELS as f64 / (width * height)).sqrt());
    let (w, h) = (
        (width * scale).floor() as u32,
        (height * scale).floor() as u32,
    );
    if w < 8 || h < 8 {
        return None;
    }
    let mut image = tiny_skia::Pixmap::new(w, h)?;
    if white_background {
        image.fill(tiny_skia::Color::WHITE);
    }
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height()),
        &mut image.as_mut(),
    );
    if image.pixels().iter().all(|pixel| {
        if white_background {
            pixel.red() == 255 && pixel.green() == 255 && pixel.blue() == 255
        } else {
            pixel.alpha() == 0
        }
    }) {
        return None;
    }
    image.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        io::{Cursor, Write},
    };

    fn word_projection(bytes: &[u8], content_policy: ContentPolicy) -> Document {
        crate::read_document_bytes_with_options(
            bytes,
            false,
            &HashSet::new(),
            crate::ReadOptions {
                content_policy,
                ..Default::default()
            },
        )
        .unwrap()
        .document
    }

    fn colors(visible: [u8; 4], cropped: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(60, 30, |x, _| {
            image::Rgba(if x < 30 { visible } else { cropped })
        });
        let mut encoded = Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        encoded.into_inner()
    }

    fn drawing(id: usize, crop: &str) -> String {
        format!(
            r#"<w:drawing><wp:inline><wp:extent cx="914400" cy="457200"/><wp:docPr id="{id}" name="Picture {id}"/>
        <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic>
        <pic:nvPicPr><pic:cNvPr id="{id}" name="Picture"/><pic:cNvPicPr/></pic:nvPicPr>
        <pic:blipFill><a:blip r:embed="rId{id}"/>{crop}<a:stretch><a:fillRect/></a:stretch></pic:blipFill>
        <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></a:xfrm><a:prstGeom prst="rect"/></pic:spPr>
        </pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing>"#
        )
    }

    fn sample_docx(body: &str, images: Vec<Vec<u8>>) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let content_types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let doc = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
             xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
             xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
             xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
             xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>{body}</w:body></w:document>"#
        );
        let relations = images.iter().enumerate().map(|(index, _)| {
            let n = index + 1;
            format!(r#"<Relationship Id="rId{n}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/{n}.png"/>"#)
        }).collect::<String>();
        let rel = format!(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{relations}</Relationships>"#
        );
        for (path, bytes) in [
            ("[Content_Types].xml", content_types.as_bytes()),
            ("word/document.xml", doc.as_bytes()),
            ("word/_rels/document.xml.rels", rel.as_bytes()),
        ] {
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        for (index, image) in images.iter().enumerate() {
            zip.start_file(
                format!("word/media/{}.png", index + 1),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(image).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn office_ocr_preserves_native_text_and_omits_hidden_or_cropped_pixels() {
        let first = drawing(1, r#"<a:srcRect r="50000"/>"#);
        let second = drawing(2, "");
        let body = format!(
            r#"<w:p><w:r><w:t>Native text</w:t>{first}</w:r>
            <w:r><w:rPr><w:vanish/></w:rPr>{second}</w:r>
            <w:del><w:r>{second}</w:r></w:del></w:p>"#
        );
        let bytes = sample_docx(
            &body,
            vec![
                colors([0, 0, 255, 255], [255, 0, 0, 255]),
                colors([255, 0, 0, 255], [255, 0, 0, 255]),
            ],
        );
        let mut projection = word_projection(&bytes, ContentPolicy::Complete);
        let mut count = 0;
        let updated = append_recognized(&bytes, &mut projection, ContentPolicy::Complete, |png| {
            let raster = image::load_from_memory(png).unwrap().into_rgb8();
            assert!(raster.pixels().any(|pixel| pixel[2] > 128 && pixel[0] < 50));
            assert!(!raster.pixels().any(|pixel| pixel[0] > 128 && pixel[2] < 50));
            count += 1;
            Ok(vec!["Visible OCR".into()])
        })
        .unwrap();
        assert!(updated);
        assert_eq!(count, 1);
        assert!(matches!(projection.sections[0].blocks.as_slice(), [
            Block::Paragraph(text), Block::Picture(picture)
        ] if text == "Native text" && picture.alt() == "Picture 1"));
        let markdown =
            crate::render::markdown_with_assets(&projection, Some("sample.assets")).unwrap();
        assert!(markdown.contains("<img src=\"sample.assets/img-0001.png\" alt=\"Picture 1\" width=\"96\" height=\"48\">\n\n<details class=\"ocr-extraction\">"));
        assert!(markdown.contains("Visible OCR"));
        let refused = append_recognized(&bytes, &mut projection, ContentPolicy::Sanitized, |_| {
            panic!("sanitized must never invoke the OCR engine")
        });
        assert!(refused.is_err());
    }

    #[test]
    fn office_ocr_does_not_attach_partial_results_when_recognition_fails() {
        let body = format!(
            "<w:p><w:r>{}</w:r></w:p><w:p><w:r>{}</w:r></w:p>",
            drawing(1, ""),
            drawing(2, "")
        );
        let pixels = colors([0, 0, 255, 255], [0, 0, 255, 255]);
        let bytes = sample_docx(&body, vec![pixels.clone(), pixels]);
        let mut projection = word_projection(&bytes, ContentPolicy::Visible);
        let mut calls = 0;
        let result = append_recognized(&bytes, &mut projection, ContentPolicy::Visible, |_| {
            calls += 1;
            if calls == 1 {
                Ok(vec!["OCR on first picture".into()])
            } else {
                Err(Error::Unsupported("OCR engine failed"))
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
        let markdown =
            crate::render::markdown_with_assets(&projection, Some("sample.assets")).unwrap();
        assert!(!markdown.contains("ocr-extraction"));
    }

    #[test]
    fn pptx_rasterization_respects_occlusion_and_ignores_external_images() {
        let red = STANDARD.encode(colors([255, 0, 0, 255], [255, 0, 0, 255]));
        let picture = format!(
            r#"<image data-docredock-kind="picture" href="data:image/png;base64,{red}" width="60" height="30"/>"#
        );
        let viewport = |elements: &str| {
            format!(r#"<svg xmlns="{SVG_NAMESPACE}" width="60" height="30">{elements}</svg>"#)
        };
        assert!(rendered_picture_png(&viewport(&picture), true).is_some());
        let cover = format!(r#"{picture}<rect width="60" height="30" fill="white"/>"#);
        assert!(rendered_picture_png(&viewport(&cover), true).is_none());
        let external = r#"<image data-docredock-kind="picture" href="https://example.invalid/private.png" width="60" height="30"/>"#;
        assert!(rendered_picture_png(&viewport(external), true).is_none());
    }

    #[test]
    fn word_floating_pictures_require_known_geometry_and_no_other_foreground_layer() {
        let page = r#"<div class="wl-page" style="--wl-text-width:400pt;--wl-text-height:600pt">"#;
        let frame = r#"<span class="wl-anchor-origin"><img class="wl-floating" data-docredock-picture="34" style="left:calc(0pt + 18.000000pt);top:auto;margin-top:calc(0pt + 9.000000pt);width:216pt;height:126pt;z-index:3" src="data:image/svg+xml;base64,AAAA"/></span>"#;
        assert_eq!(
            word_picture_tags(&format!("{page}{frame}</div>")).collect::<Vec<_>>(),
            [(34, true, "AAAA")]
        );
        assert_eq!(
            word_picture_tags(&format!("{page}{frame}{frame}</div>")).count(),
            0
        );
        assert_eq!(
            word_picture_tags(&format!(
                "{page}<div style=\"overflow:hidden\">{frame}</div></div>"
            ))
            .count(),
            0
        );
        let behind = frame.replace("z-index:3", "z-index:-1");
        assert_eq!(
            word_picture_tags(&format!("{page}{behind}</div>")).count(),
            0
        );
        let inline = r#"<img class="wl-picture" data-docredock-picture="12" style="width:252pt" src="data:image/svg+xml;base64,BBBB"/>"#;
        let different_paragraphs = format!("{page}<p>{inline}</p><p>{frame}</p></div>");
        assert_eq!(
            word_picture_tags(&different_paragraphs).collect::<Vec<_>>(),
            [(12, false, "BBBB"), (34, true, "AAAA")]
        );
        let same_paragraph = format!("{page}<p>{frame}{inline}</p></div>");
        assert_eq!(
            word_picture_tags(&same_paragraph).collect::<Vec<_>>(),
            [(34, true, "AAAA")]
        );
        let unknown_position =
            frame.replace("margin-top:calc(0pt + 9.000000pt)", "margin-top:-9pt");
        assert_eq!(
            word_picture_tags(&format!("{page}<p>{inline}</p>{unknown_position}</div>")).count(),
            0
        );
    }

    #[test]
    fn conversion_qa_word_anchor_reaches_ocr_as_rendered_pixels() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Docx/complex-design-doc.docx");
        let bytes = std::fs::read(path).unwrap();
        let mut projection = word_projection(&bytes, ContentPolicy::Visible);
        let mut sizes = Vec::new();
        assert!(
            append_recognized(&bytes, &mut projection, ContentPolicy::Visible, |png| {
                let dimensions = image::load_from_memory(png).unwrap();
                sizes.push((dimensions.width(), dimensions.height()));
                Ok(vec!["OCR sample".into()])
            })
            .unwrap()
        );
        assert_eq!(sizes, [(864, 504)]);
        let markdown =
            crate::render::markdown_with_assets(&projection, Some("fixture.assets")).unwrap();
        assert!(markdown.contains("<img src=\"fixture.assets/img-0001.png\" alt=\"Picture 1\" width=\"336\" height=\"196\">"));
        assert!(markdown.contains("<img src=\"fixture.assets/img-0002.png\" alt=\"Picture 2\" width=\"288\" height=\"168\">\n\n<details class=\"ocr-extraction\">"));
    }
}
