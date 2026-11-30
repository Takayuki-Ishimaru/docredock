//! Creates new documents from Markdown.

use crate::{ensure_output_can_be_replaced, persist_output, read_input, Error};
use base64::{engine::general_purpose::STANDARD, Engine};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

mod assets;
mod blocks;
mod mermaid;

pub(crate) fn inferred_diagram_svg(source: &str) -> Result<String, &'static str> {
    mermaid::render(source).map(|diagram| diagram.svg)
}
mod ooxml;
mod pdf;

const MAX_MARKDOWN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TITLE_BYTES: usize = 16 * 1024;
const MAX_BLOCKS: usize = 50_000;
const MAX_DEPTH: usize = 64;
const MAX_TABLE_CELLS: usize = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Docx,
    Pptx,
    Xlsx,
    Pdf,
    Html,
}

use Format as RenderFormat;

impl Format {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "docx" => Some(Self::Docx),
            "pptx" => Some(Self::Pptx),
            "xlsx" => Some(Self::Xlsx),
            "pdf" => Some(Self::Pdf),
            "html" => Some(Self::Html),
            _ => None,
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Xlsx => "xlsx",
            Self::Pdf => "pdf",
            Self::Html => "html",
        }
    }
}

#[derive(Debug, Default)]
pub struct Options<'a> {
    pub title: Option<&'a str>,
    pub template_path: Option<&'a Path>,
    pub font_path: Option<&'a Path>,
    pub font_face_index: Option<u32>,
    pub mermaid_executable: Option<&'a Path>,
}

#[derive(Debug)]
pub struct RenderResult {
    pub output_path: PathBuf,
    pub bytes_written: u64,
    pub fidelity: &'static str,
    pub warnings: Vec<String>,
}

/// Renders a UTF-8 Markdown file to a new document, with atomic publication.
pub fn render_file(
    source: &Path,
    output: Option<&Path>,
    format: Format,
    overwrite: bool,
    options: &Options<'_>,
) -> Result<RenderResult, Error> {
    validate_options(format, options)?;
    let output = std::path::absolute(
        output.map_or_else(|| source.with_extension(format.extension()), Path::to_owned),
    )?;
    if output.as_os_str() == OsStr::new("-") || output.file_name() == Some(OsStr::new("-")) {
        return Err(Error::InvalidInput("Render needs a file destination."));
    }
    ensure_output_can_be_replaced(source, &output)?;
    protect_render_inputs(format, options, &output)?;
    if !overwrite && fs::symlink_metadata(&output).is_ok() {
        return Err(Error::Exists(output));
    }
    let data = read_input(source, MAX_MARKDOWN_BYTES)?;
    let markdown = std::str::from_utf8(&data).map_err(invalid)?;
    let parent = output.parent().ok_or(Error::InvalidInput(
        "Render output has no parent directory.",
    ))?;
    fs::create_dir_all(parent)?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    let mut assets = assets::Assets::new(source, &output)?;
    let warnings = write(
        markdown,
        staging.as_file_mut(),
        format,
        options,
        &mut assets,
    )?;
    let bytes_written = staging.as_file().metadata()?.len();
    if bytes_written > MAX_OUTPUT_BYTES {
        return Err(Error::Unsupported("The rendered document exceeds 256 MiB."));
    }
    staging.as_file().sync_all()?;
    crate::cancellation::checkpoint()?;
    protect_render_inputs(format, options, &output)?;
    assets.protect_inputs()?;
    persist_output(source, &output, overwrite, staging)?;
    let fidelity = if options.template_path.is_some() {
        "F2"
    } else {
        "F3"
    };
    Ok(RenderResult {
        output_path: output,
        bytes_written,
        fidelity,
        warnings,
    })
}

fn protect_render_inputs(
    format: Format,
    options: &Options<'_>,
    output: &Path,
) -> Result<(), Error> {
    if let Some(template) = options.template_path {
        ensure_output_can_be_replaced(template, output)?;
    }
    if format == Format::Pdf {
        let environment = std::env::var_os("DOCREDOCK_PDF_FONT_PATH")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        if let Some(font) = options.font_path.or(environment.as_deref()) {
            ensure_output_can_be_replaced(font, output)?;
        }
    }
    Ok(())
}

fn validate_options(format: Format, options: &Options<'_>) -> Result<(), Error> {
    if options.template_path.is_some() && matches!(format, Format::Pdf | Format::Html) {
        return Err(Error::Unsupported(
            "Only DOCX, PPTX and XLSX accept an Office template.",
        ));
    }
    if options.mermaid_executable.is_some() {
        return Err(Error::Unsupported(
            "Mermaid rendering is built in and does not accept an external executable.",
        ));
    }
    if format != Format::Pdf && (options.font_path.is_some() || options.font_face_index.is_some()) {
        return Err(Error::InvalidInput(
            "PDF font options require --format pdf.",
        ));
    }
    validate_title_len(options.title.map_or(0, str::len))
}

fn validate_title_len(bytes: usize) -> Result<(), Error> {
    if bytes > MAX_TITLE_BYTES {
        return Err(Error::InvalidInput("The render title exceeds 16 KiB."));
    }
    Ok(())
}

pub(crate) fn render_pdf_fallback(markdown: &str, output: &mut File) -> Result<Vec<String>, Error> {
    write(
        markdown,
        output,
        Format::Pdf,
        &Options::default(),
        &mut assets::Assets::default(),
    )
}

pub(crate) fn protect_pdf_fallback_font(output: &Path) -> Result<(), Error> {
    protect_render_inputs(Format::Pdf, &Options::default(), output)
}

fn write(
    markdown: &str,
    output: &mut File,
    format: Format,
    options: &Options<'_>,
    assets: &mut assets::Assets<'_>,
) -> Result<Vec<String>, Error> {
    if markdown.len() as u64 > MAX_MARKDOWN_BYTES {
        return Err(Error::Unsupported(
            "Render inputs are limited to 16 MiB of Markdown.",
        ));
    }
    let (markdown, _) = projection_body(markdown)?;
    let (blocks, warnings) = blocks::parse(markdown, format, assets)?;
    if blocks.is_empty() {
        return Err(Error::InvalidInput(
            "The Markdown has no renderable document content.",
        ));
    }
    match format {
        Format::Docx | Format::Pptx | Format::Xlsx => ooxml::write(
            output,
            format,
            &blocks,
            options.title,
            options.template_path,
        )?,
        Format::Pdf => pdf::write(output, &blocks, options)?,
        Format::Html => {
            let title = options
                .title
                .map(str::to_owned)
                .or_else(|| {
                    blocks.iter().find_map(|block| match block {
                        blocks::Block::Line(blocks::LineKind::Heading(_), runs) => {
                            Some(blocks::plain(runs))
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| "DocRedock Preview".into());
            html(output, markdown, &title, assets)?;
        }
    }
    Ok(warnings)
}

pub(crate) fn projection_body(markdown: &str) -> Result<(&str, bool), Error> {
    let markdown = markdown.trim_start_matches('\u{feff}');
    let mut lines = markdown.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return Ok((markdown, false));
    }
    let mut offset = first.len();
    let mut is_projection = false;
    for line in lines {
        if offset > 32 * 1024 {
            break;
        }
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line == "---" {
            return Ok((
                if is_projection {
                    &markdown[offset..]
                } else {
                    markdown
                },
                is_projection,
            ));
        }
        is_projection |= line
            .trim_start()
            .split_once(':')
            .is_some_and(|(key, _)| key.trim_end() == "drmd_schema");
    }
    if is_projection {
        Err(Error::InvalidInput(
            "The DRMD projection header is not closed.",
        ))
    } else {
        Ok((markdown, false))
    }
}

fn html(
    file: &mut File,
    markdown: &str,
    title: &str,
    assets: &assets::Assets<'_>,
) -> Result<(), Error> {
    let mut output = String::from(concat!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">",
        "<title>",
    ));
    escape_html(&mut output, title);
    output.push_str(concat!(
        "</title><style>body{font:1rem/1.65 system-ui,sans-serif;max-width:68rem;margin:2rem auto;padding:0 1.25rem;color:#172033}",
        "h1,h2,h3{line-height:1.25}th,td{padding:.4rem .7rem;border:1px solid #d8deea}",
        "table{border-collapse:collapse;max-width:100%}th{background:#edf2fa}pre{overflow:auto;background:#f2f5fa;padding:1rem}",
        "code{font-family:ui-monospace,monospace}blockquote{border-left:.2rem solid #d8deea;padding-left:1rem}",
        "img{max-width:100%;height:auto}figure{margin:1rem 0}",
        "</style></head><body><main>",
    ));
    let mut writer = io::BufWriter::new(HtmlOutput {
        file,
        remaining: MAX_OUTPUT_BYTES,
    });
    writer.write_all(output.as_bytes())?;
    let mut links = Vec::new();
    let mut images = Vec::new();
    let mut parser = Parser::new_ext(markdown, blocks::options());
    let mut code_events = std::collections::VecDeque::new();
    let events = std::iter::from_fn(|| loop {
        if let Some(event) = code_events.pop_front() {
            return Some(event);
        }
        match parser.next()? {
            Event::Html(_) | Event::InlineHtml(_) => {}
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let raster = if images.is_empty() {
                    assets.cached_image(&dest_url)
                } else {
                    None
                };
                images.push(raster.is_some());
                if let Some(raster) = raster {
                    return Some(Event::Start(Tag::Image {
                        link_type,
                        dest_url: format!("data:image/png;base64,{}", STANDARD.encode(&raster.png))
                            .into(),
                        title,
                        id,
                    }));
                }
            }
            event @ Event::End(TagEnd::Image) => {
                if images.pop().unwrap_or(false) {
                    return Some(event);
                }
            }
            Event::Start(tag @ Tag::Link { .. }) => {
                let Tag::Link { ref dest_url, .. } = tag else {
                    unreachable!()
                };
                let allowed = safe_link(dest_url);
                links.push(allowed);
                if allowed {
                    return Some(Event::Start(tag));
                }
            }
            event @ Event::End(TagEnd::Link) => {
                if links.pop().unwrap_or(false) {
                    return Some(event);
                }
            }
            Event::Start(Tag::CodeBlock(kind)) if blocks::mermaid_fence(&kind) => {
                let mut source = String::new();
                for event in parser.by_ref() {
                    match event {
                        Event::Text(text) => source.push_str(&text),
                        Event::End(TagEnd::CodeBlock) => break,
                        _ => {}
                    }
                }
                if let Some(svg) = assets
                    .cached_diagram(&source)
                    .and_then(|asset| asset.svg.as_ref())
                {
                    let figure = format!(
                        r#"<figure><img alt="Mermaid diagram" src="data:image/svg+xml;base64,{}"></figure>"#,
                        STANDARD.encode(svg)
                    );
                    return Some(Event::Html(figure.into()));
                }
                code_events.push_back(Event::Text(source.into()));
                code_events.push_back(Event::End(TagEnd::CodeBlock));
                return Some(Event::Start(Tag::CodeBlock(kind)));
            }
            event => return Some(event),
        }
    });
    pulldown_cmark::html::write_html_io(&mut writer, events)?;
    writer.write_all(b"</main></body></html>\n")?;
    writer.flush()?;
    Ok(())
}

struct HtmlOutput<'a> {
    file: &'a mut File,
    remaining: u64,
}

impl Write for HtmlOutput<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.remaining {
            return Err(io::Error::other("The rendered HTML exceeds 256 MiB."));
        }
        let written = self.file.write(data)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(crate) fn safe_link(value: &str) -> bool {
    if value.is_empty()
        || value.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '\\'
        })
        || value.starts_with("//")
    {
        return false;
    }
    value.split_once(':').is_none_or(|(scheme, _)| {
        ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    })
}

fn escape_html(output: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(character),
        }
    }
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::InvalidDocument(error.to_string().into())
}
