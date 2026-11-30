use crate::review::{ReviewBlock, ReviewPage, ReviewRegion};
use docredock_rust::{
    Block, Format, ocr, read_document_with_sheets, read_slide_layouts, render_document_markdown,
    render_section_markdown,
};
use eframe::egui;
use resvg::{tiny_skia, usvg};
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    sync::{Arc, OnceLock},
};

const MAX_RASTER_PAGES: usize = 12;
const MAX_DISPLAY_EDGE: f32 = 1600.0;

pub(crate) fn load(
    source: &Path,
    markdown: &Path,
    allow_pdf: bool,
    language: Option<&str>,
    sheets: &[String],
) -> Result<Vec<ReviewPage>, String> {
    load_with_pdf_renderer(
        source,
        markdown,
        allow_pdf,
        language,
        sheets,
        |source, page| ocr::rasterize_pdf_page(source, page).map_err(message),
    )
}

fn load_with_pdf_renderer(
    source: &Path,
    markdown: &Path,
    allow_pdf: bool,
    language: Option<&str>,
    sheets: &[String],
    rasterize: impl Fn(&Path, usize) -> Result<Vec<u8>, String>,
) -> Result<Vec<ReviewPage>, String> {
    let mut scanned = BTreeMap::new();
    let document = match language {
        Some(language) => {
            ocr::read_scanned_pdf_with_pages(source, language, |number, png, lines| {
                if number <= MAX_RASTER_PAGES {
                    scanned.insert(number, pdf_preview(png, lines));
                }
            })
        }
        None => read_document_with_sheets(source, allow_pdf, sheets),
    }
    .map_err(message)?;
    let mut layouts = if document.format == Format::Pptx {
        read_slide_layouts(source).map_err(message).map(|slides| {
            slides
                .into_iter()
                .take(MAX_RASTER_PAGES)
                .map(|page| (page.slide_number, page.svg))
                .collect::<BTreeMap<_, _>>()
        })
    } else {
        Ok(BTreeMap::new())
    };
    let file = std::fs::File::open(markdown).map_err(message)?;
    let mut snapshot = String::new();
    file.take((64 << 20) + 1)
        .read_to_string(&mut snapshot)
        .map_err(message)?;
    if snapshot.len() > 64 << 20 {
        return Err("Markdownが64 MiBを超えています。".into());
    }
    let matches_projection =
        render_document_markdown(&document).is_ok_and(|value| value == snapshot);
    let markdown_snapshot: Arc<str> = snapshot.into();
    let show_snapshot = !matches_projection || document.sections.len() == 1;
    let mut pages = Vec::with_capacity(document.sections.len());
    for (idx, section) in document.sections.into_iter().enumerate() {
        let markdown = if show_snapshot {
            markdown_snapshot.clone()
        } else {
            render_section_markdown(&section).map_err(message)?.into()
        };
        let title = section.title.unwrap_or_else(|| "本文".into());
        let mut regions = Vec::new();
        let rendered = if idx >= MAX_RASTER_PAGES {
            Ok(None)
        } else {
            (|| match document.format {
                Format::Pptx => {
                    let number = section_number(&title, "Slide ")?;
                    layouts
                        .as_mut()
                        .map_err(|reason| reason.clone())?
                        .remove(&number)
                        .as_deref()
                        .map(svg)
                        .transpose()
                }
                Format::Pdf => {
                    let number = section_number(&title, "Page ")?;
                    let (image, boxes) = match scanned.remove(&number) {
                        Some(preview) => preview?,
                        None => pdf_preview(&rasterize(source, number)?, &[])?,
                    };
                    regions = boxes;
                    Ok(Some(image))
                }
                _ => Ok(None),
            })()
        };
        let (image, preview_issue) = match rendered {
            Ok(image) => (image, None),
            Err(error) => (None, Some(error)),
        };
        let blocks = section
            .blocks
            .into_iter()
            .filter_map(|block| {
                Some(match block {
                    Block::Paragraph(text) => ReviewBlock::Paragraph(text),
                    Block::Table(rows) => ReviewBlock::Table(rows),
                    Block::RevisionParagraph(text) => ReviewBlock::Paragraph(text.into_text()),
                    Block::RevisionTable(rows) => ReviewBlock::Table(
                        rows.into_iter()
                            .map(|row| row.into_iter().map(|cell| cell.into_text()).collect())
                            .collect(),
                    ),
                    Block::Diagram(diagram) => ReviewBlock::Paragraph(diagram.mermaid().to_owned()),
                    Block::Picture(picture) => ReviewBlock::Paragraph(picture.alt().to_owned()),
                    Block::PptxText(_) | Block::WordBreak(_) => return None,
                })
            })
            .collect();
        pages.push(ReviewPage {
            title,
            markdown,
            matches_projection,
            source_blocks: matches!(document.format, Format::Docx | Format::Xlsx),
            blocks,
            image,
            preview_issue,
            regions,
        });
    }
    Ok(pages)
}

fn pdf_preview(
    png: &[u8],
    lines: &[ocr::Line],
) -> Result<(egui::ColorImage, Vec<ReviewRegion>), String> {
    let decoded =
        image::load_from_memory_with_format(png, image::ImageFormat::Png).map_err(message)?;
    let w = decoded.width() as f32;
    let h = decoded.height() as f32;
    let regions = lines
        .iter()
        .take(2_000)
        .map(|line| ReviewRegion {
            label: line.text.clone(),
            rect: [
                line.x as f32 / w,
                line.y as f32 / h,
                line.width as f32 / w,
                line.height as f32 / h,
            ],
        })
        .collect();
    let display = decoded
        .thumbnail(MAX_DISPLAY_EDGE as u32, MAX_DISPLAY_EDGE as u32)
        .to_rgba8();
    let size = [display.width() as usize, display.height() as usize];
    Ok((
        egui::ColorImage::from_rgba_unmultiplied(size, display.as_raw()),
        regions,
    ))
}

fn section_number(title: &str, prefix: &str) -> Result<usize, String> {
    title
        .strip_prefix(prefix)
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| format!("ページ番号を確認できません。{title}"))
}

fn svg(data: &str) -> Result<egui::ColorImage, String> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONTS.get_or_init(|| {
        let mut database = usvg::fontdb::Database::new();
        database.load_system_fonts();
        Arc::new(database)
    });
    let options = usvg::Options {
        fontdb: fontdb.clone(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(data, &options).map_err(message)?;
    let size = tree.size();
    let scale = (MAX_DISPLAY_EDGE / size.width().max(size.height())).min(1.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "元スライドの画像を確保できません。".to_owned())?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(egui::ColorImage::from_rgba_premultiplied(
        [width as usize, height as usize],
        pixmap.data(),
    ))
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(relative: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures")
            .join(relative)
    }

    #[test]
    fn review_of_a_multislide_document_shows_the_actual_edited_markdown() {
        let directory = tempfile::tempdir().unwrap();
        let source = fixture("Pptx/schedule-shape-grid-gapped.pptx");
        let export =
            docredock_rust::export_markdown(&source, directory.path(), false, false).unwrap();
        let pages = load(&source, &export.output_path, false, None, &[]).unwrap();
        assert!(pages.len() > 1);
        assert!(pages.iter().all(|page| page.matches_projection));
        std::fs::write(&export.output_path, "# 手修正した出力\n").unwrap();
        let pages = load(&source, &export.output_path, false, None, &[]).unwrap();
        assert!(
            pages
                .iter()
                .all(|page| !page.matches_projection && page.markdown.contains("手修正した出力"))
        );
        assert!(Arc::ptr_eq(&pages[0].markdown, &pages[1].markdown));
    }

    #[test]
    fn review_loads_a_rasterized_slide_and_saved_text_from_a_real_presentation() {
        let directory = tempfile::tempdir().unwrap();
        let source = fixture("Pptx/schedule-shape-grid-gapped.pptx");
        let export =
            docredock_rust::export_markdown(&source, directory.path(), false, false).unwrap();
        let pages = load(&source, &export.output_path, false, None, &[]).unwrap();
        let first = &pages[0];
        assert!(first.matches_projection);
        assert!(first.markdown.contains("隙間のある図形格子"));
        let image = first.image.as_ref().unwrap();
        assert!(image.size[0] > 100 && image.size[1] > 100);
        assert!(
            image
                .pixels
                .iter()
                .any(|color| *color != egui::Color32::WHITE)
        );
    }

    #[test]
    fn a_missing_pdf_renderer_still_shows_the_saved_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture("Evaluation/V030/onecol.pdf");
        let export = docredock_rust::export_markdown(&source, dir.path(), true, false).unwrap();
        let pages =
            load_with_pdf_renderer(&source, &export.output_path, true, None, &[], |_, _| {
                Err("pdftoppm is unavailable".into())
            })
            .unwrap();
        assert!(pages[0].markdown.contains("Revenue policy."));
        assert!(pages[0].image.is_none());
        assert!(
            pages[0]
                .preview_issue
                .as_ref()
                .unwrap()
                .contains("pdftoppm")
        );
    }

    #[test]
    fn review_uses_the_original_worksheet_filter_for_a_saved_export() {
        let directory = tempfile::tempdir().unwrap();
        let source = fixture("Xlsx/schedule-arrows.xlsx");
        let target = directory.path().join("表.md");
        let document = read_document_with_sheets(&source, false, &[]).unwrap();
        assert!(document.sections.len() > 1);
        let selected = [document.sections[1].title.clone().unwrap()];
        docredock_rust::export_markdown_to_with_sheets(&source, &target, false, false, &selected)
            .unwrap();
        let pages = load(&source, &target, false, None, &selected).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].title, selected[0]);
        assert!(pages[0].matches_projection);
        assert!(pages[0].source_blocks);
        assert!(!pages[0].blocks.is_empty());
    }
}
