use crate::{
    checked_sheet_selection, output_path, read_document_bytes_with_options, read_input,
    slide_layouts_bytes, word_revisions::RevisionReport, write_output, Block, ContentPolicy,
    Document, Error, Exported, Format, ReadOptions, MAX_FILE_BYTES,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::Path;

const MAX_HTML_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Layout {
    #[default]
    Auto,
    Source,
    Structured,
}

impl Layout {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "source" => Some(Self::Source),
            "structured" => Some(Self::Structured),
            _ => None,
        }
    }
}

pub fn export_html(
    source: &Path,
    directory: &Path,
    allow_pdf: bool,
    overwrite: bool,
    layout: Layout,
) -> Result<Exported, Error> {
    let output = output_path(source, directory, ".html")?;
    export_html_to(source, &output, allow_pdf, overwrite, layout)
}

pub fn export_html_to(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
    layout: Layout,
) -> Result<Exported, Error> {
    export_html_to_with_sheets(source, output, allow_pdf, overwrite, layout, &[])
}

pub fn export_html_to_with_sheets(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
    layout: Layout,
    sheets: &[String],
) -> Result<Exported, Error> {
    let (format, html) = render_html_with_sheets(source, allow_pdf, layout, sheets)?;
    write_html(source, output, overwrite, format, &html)
}

fn write_html(
    source: &Path,
    output: &Path,
    overwrite: bool,
    format: Format,
    html: &str,
) -> Result<Exported, Error> {
    write_output(source, output, overwrite, html.as_bytes())?;
    Ok(Exported {
        format,
        output_path: output.to_owned(),
        bytes_written: html.len() as u64,
    })
}

pub fn render_html(
    source: &Path,
    allow_pdf: bool,
    layout: Layout,
) -> Result<(Format, String), Error> {
    render_html_with_sheets(source, allow_pdf, layout, &[])
}

pub fn render_html_with_sheets(
    source: &Path,
    allow_pdf: bool,
    layout: Layout,
    sheets: &[String],
) -> Result<(Format, String), Error> {
    render_html_with_options(source, allow_pdf, layout, sheets, ReadOptions::default())
        .map(|(format, html, _, _)| (format, html))
}

pub fn export_html_to_with_options(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
    layout: Layout,
    sheets: &[String],
    options: ReadOptions,
) -> Result<(Exported, Vec<serde_json::Value>, RevisionReport), Error> {
    export_html_to_with_model_playback(
        source, output, allow_pdf, overwrite, layout, sheets, options, false,
    )
}

pub fn export_html_to_with_model_playback(
    source: &Path,
    output: &Path,
    allow_pdf: bool,
    overwrite: bool,
    layout: Layout,
    sheets: &[String],
    options: ReadOptions,
    animate_3d: bool,
) -> Result<(Exported, Vec<serde_json::Value>, RevisionReport), Error> {
    let (format, html, diagnostics, revisions) =
        render_html_with_model_playback(source, allow_pdf, layout, sheets, options, animate_3d)?;
    Ok((
        write_html(source, output, overwrite, format, &html)?,
        diagnostics,
        revisions,
    ))
}

pub fn render_html_with_options(
    source: &Path,
    allow_pdf: bool,
    layout: Layout,
    sheets: &[String],
    options: ReadOptions,
) -> Result<(Format, String, Vec<serde_json::Value>, RevisionReport), Error> {
    render_html_with_model_playback(source, allow_pdf, layout, sheets, options, false)
}

pub fn render_html_with_model_playback(
    source: &Path,
    allow_pdf: bool,
    layout: Layout,
    sheets: &[String],
    options: ReadOptions,
    animate_3d: bool,
) -> Result<(Format, String, Vec<serde_json::Value>, RevisionReport), Error> {
    let selection = checked_sheet_selection(sheets)?;
    let bytes = read_input(source, MAX_FILE_BYTES)?;
    let format = if bytes.starts_with(b"%PDF-") {
        if !allow_pdf {
            return Err(Error::Unsupported("PDF input requires --allow-pdf."));
        }
        Format::Pdf
    } else {
        crate::open_office(&bytes)?.1
    };
    if !selection.is_empty() && format != Format::Xlsx {
        return Err(Error::InvalidInput(
            "Worksheet selection requires XLSX input.",
        ));
    }
    let sensitive_policy = options.content_policy != ContentPolicy::Visible;
    let layout = if animate_3d {
        if !matches!(format, Format::Docx | Format::Xlsx | Format::Pptx)
            || sensitive_policy
            || layout == Layout::Structured
        {
            return Err(Error::InvalidInput(
                "3D animation playback requires visible Office source HTML.",
            ));
        }
        Layout::Source
    } else {
        layout
    };
    let mut html = start_document(source);
    if sensitive_policy && layout == Layout::Source {
        return Err(Error::Unsupported(
            "The selected content policy requires structured HTML.",
        ));
    }
    // For Word, verify the revision policy before producing native-only source layout. The
    // structured renderer can preserve tracked projections when the source layout cannot.
    let check_word = format == Format::Docx;
    let structured = sensitive_policy
        || layout == Layout::Structured
        || layout == Layout::Auto && format != Format::Pptx;
    let projection = (structured || check_word)
        .then(|| read_document_bytes_with_options(&bytes, allow_pdf, &selection, options))
        .transpose()?;
    let mut diagnostics = Vec::new();
    let mut revisions = RevisionReport::default();
    if let Some(projection) = &projection {
        diagnostics = projection.diagnostics(options.revisions);
        revisions = projection.revisions;
    }
    if structured
        || revisions.sharing_required(options.revisions)
        || revisions.final_table_grid_unresolved
    {
        if animate_3d {
            return Err(Error::Unsupported(
                "3D animation playback requires a supported native source layout.",
            ));
        }
        append_document(
            &mut html,
            &projection
                .expect("structured projection has been read")
                .document,
        )?;
    } else if format == Format::Pptx {
        let slides = if animate_3d {
            crate::layout::with_model_playback(|| slide_layouts_bytes(&bytes))?
        } else {
            slide_layouts_bytes(&bytes)?
        };
        if slides.is_empty() {
            return Err(Error::Unsupported(
                "The presentation has no visible slides.",
            ));
        }
        for slide in slides {
            html.push_str("<figure><figcaption>Slide ");
            html.push_str(&slide.slide_number.to_string());
            html.push_str("</figcaption><img alt=\"Slide ");
            html.push_str(&slide.slide_number.to_string());
            html.push_str("\" src=\"data:image/svg+xml;base64,");
            STANDARD.encode_string(slide.svg.as_bytes(), &mut html);
            html.push_str("\"></figure>\n");
            limit(&html)?;
        }
    } else if format == Format::Pdf && layout == Layout::Source {
        append_pdf_pages(&mut html, bytes)?;
    } else if layout == Layout::Source {
        let (archive, _) = crate::open_office(&bytes)?;
        let render = || crate::office::render_source_html(archive, format, &mut html, &selection);
        if animate_3d {
            crate::layout::with_model_playback(render)
        } else {
            render()
        }
        .map_err(Error::InvalidDocument)?;
    }
    html.push_str("</main></body></html>\n");
    Ok((format, html, diagnostics, revisions))
}

pub fn export_document_html_to(
    source: &Path,
    output: &Path,
    overwrite: bool,
    document: &Document,
) -> Result<Exported, Error> {
    let html = render_projected_html(source, document)?;
    write_html(source, output, overwrite, document.format, &html)
}

pub fn render_projected_html(source: &Path, document: &Document) -> Result<String, Error> {
    let mut html = start_document(source);
    append_document(&mut html, document)?;
    html.push_str("</main></body></html>\n");
    Ok(html)
}

fn start_document(source: &Path) -> String {
    let title = source.file_stem().unwrap_or_default().to_string_lossy();
    let mut html = String::from(concat!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">\n",
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n",
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; ",
        "style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\n<title>",
    ));
    escape(&mut html, &title);
    html.push_str("</title><style>body{font:16px system-ui,sans-serif;margin:2rem auto;padding:0 1rem;max-width:72rem;color:#202124;background:#f7f7f8}main{overflow-wrap:anywhere}section{margin-bottom:2rem}table{border-collapse:collapse}th,td{border:1px solid #9ba1aa;padding:.35rem .6rem}th{background:#e9ebee}figure{margin:0 0 2rem;padding:0}figure img{width:100%;height:auto;background:white}p,td,th{white-space:pre-wrap}</style></head><body><main>\n");
    html
}

fn append_pdf_pages(output: &mut String, bytes: Vec<u8>) -> Result<(), Error> {
    let pdf = crate::pdf_raster::RasterDocument::open(bytes)?;
    if pdf.page_count() > 64 {
        return Err(Error::Unsupported(
            "PDF source HTML is limited to 64 pages.",
        ));
    }
    for page in 1..=pdf.page_count() {
        crate::cancellation::checkpoint()?;
        let png = pdf.page_png(page, 144)?;
        let heading = format!("<figure><figcaption>Page {page}</figcaption><img alt=\"Page {page}\" src=\"data:image/png;base64,");
        if output
            .len()
            .saturating_add(heading.len() + png.len().div_ceil(3) * 4 + 64)
            > MAX_HTML_BYTES
        {
            return Err(Error::Unsupported("The exported HTML exceeds 64 MiB."));
        }
        output.push_str(&heading);
        STANDARD.encode_string(png, output);
        output.push_str("\"></figure>\n");
    }
    Ok(())
}

fn append_document(output: &mut String, document: &Document) -> Result<(), Error> {
    let mut has_text = false;
    for section in &document.sections {
        output.push_str("<section>\n");
        if let Some(title) = &section.title {
            has_text |= document.format == Format::Pptx
                && title.starts_with("スライド ")
                && title.contains(" — ");
            output.push_str("<h2>");
            escape(output, title);
            output.push_str("</h2>\n");
        }
        for block in &section.blocks {
            match block {
                Block::Paragraph(text) if !text.trim().is_empty() => {
                    has_text = true;
                    output.push_str("<p>");
                    escape(output, text);
                    output.push_str("</p>\n");
                }
                Block::PptxText(text) if !text.is_blank() => {
                    has_text = true;
                    text.write_html(output, escape);
                }
                Block::RevisionParagraph(text) if !text.is_blank() => {
                    has_text = true;
                    text.write_paragraph_html(output);
                }
                Block::Table(rows) if rows.iter().flatten().any(|cell| !cell.trim().is_empty()) => {
                    has_text = true;
                    output.push_str("<table>\n");
                    for (index, row) in rows.iter().enumerate() {
                        output.push_str("<tr>");
                        let (open, close) = if index == 0 {
                            ("<th>", "</th>")
                        } else {
                            ("<td>", "</td>")
                        };
                        for cell in row {
                            output.push_str(open);
                            escape(output, cell);
                            output.push_str(close);
                        }
                        output.push_str("</tr>\n");
                        limit(output)?;
                    }
                    output.push_str("</table>\n");
                }
                Block::RevisionTable(rows)
                    if rows.iter().flatten().any(|cell| !cell.is_blank()) =>
                {
                    has_text = true;
                    output.push_str("<table>\n");
                    for (index, row) in rows.iter().enumerate() {
                        output.push_str("<tr>");
                        let (open, close) = if index == 0 {
                            ("<th>", "</th>")
                        } else {
                            ("<td>", "</td>")
                        };
                        for cell in row {
                            output.push_str(open);
                            cell.as_html(output);
                            output.push_str(close);
                        }
                        output.push_str("</tr>\n");
                        limit(output)?;
                    }
                    output.push_str("</table>\n");
                }
                Block::Picture(picture) => {
                    has_text = true;
                    output.push_str("<figure>");
                    picture.html(output);
                    output.push_str("</figure>\n");
                }
                Block::WordBreak(marker) => {
                    use crate::model::WordBreak;
                    output.push_str(match marker {
                        WordBreak::Page => "<hr class=\"page-break\" style=\"break-after:page\">\n",
                        WordBreak::Landscape => "<!-- section:landscape -->\n",
                        WordBreak::Portrait => "<!-- section:portrait -->\n",
                    });
                }
                Block::Diagram(diagram) if !diagram.mermaid().is_empty() => {
                    has_text = true;
                    match crate::markdown_render::inferred_diagram_svg(diagram.mermaid()) {
                        Ok(svg) => {
                            output.push_str("<figure>");
                            output.push_str(&svg);
                            output.push_str("</figure>\n");
                        }
                        Err(_) => {
                            output.push_str("<pre class=\"mermaid\">");
                            escape(output, diagram.mermaid());
                            output.push_str("</pre>\n");
                        }
                    }
                }
                _ => {}
            }
            limit(output)?;
        }
        output.push_str("</section>\n");
        limit(output)?;
    }
    if !has_text {
        return Err(Error::Unsupported("The document has no extractable text."));
    }
    Ok(())
}

fn limit(text: &str) -> Result<(), Error> {
    if text.len() > 64 << 20 {
        return Err(Error::Unsupported("The exported HTML exceeds 64 MiB."));
    }
    Ok(())
}

pub(crate) fn escape(output: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '\0' => output.push('\u{fffd}'),
            _ => output.push(ch),
        }
    }
}
