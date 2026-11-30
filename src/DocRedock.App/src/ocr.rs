use crate::{
    image_dimensions, native_ocr::NativeOcr, pdf_raster::RasterDocument, read_input, Block,
    Document, Error, Format, Section, MAX_FILE_BYTES,
};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_IMAGE_BYTES: u64 = 32 << 20;
const MAX_TSV_BYTES: u64 = 8 << 20;
const MAX_IMAGE_PIXELS: u64 = 24_000_000;
const MAX_OCR_PAGES: usize = 64;
const MAX_OCR_TIME: Duration = Duration::from_secs(300);
const MAX_PROCESS_TIME: Duration = Duration::from_secs(45);

/// Inspect the OCR provider selected by the same environment settings as conversion.
pub fn probe_languages() -> (&'static str, Vec<&'static str>) {
    if std::env::var_os("DOCREDOCK_OCR_MODELS").is_some() {
        let languages = ["eng", "jpn"]
            .into_iter()
            .filter(|language| {
                let load =
                    |language| NativeOcr::configured(language).is_ok_and(|model| model.is_some());
                load(language) || (*language == "jpn" && load("jpn+eng"))
            })
            .collect();
        return ("rten", languages);
    }
    let result = tempfile::tempdir().ok().and_then(|directory| {
        let mut command = Command::new("tesseract");
        command.arg("--list-langs");
        run(
            command,
            directory.path(),
            Instant::now() + Duration::from_secs(3),
        )
        .ok()
    });
    let languages = result.map_or_else(Vec::new, |output| {
        let text = String::from_utf8_lossy(&output.stdout);
        ["eng", "jpn"]
            .into_iter()
            .filter(|language| text.lines().any(|line| line.trim() == *language))
            .collect()
    });
    ("tesseract", languages)
}
const PDF_RASTER_DPI: u16 = 220;

#[derive(Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Line {
    pub fn json(&self) -> Value {
        json!({"text": self.text, "x": self.x, "y": self.y, "w": self.width, "h": self.height})
    }
}

pub fn recognize_image(path: &Path, language: &str) -> Result<Vec<Line>, Error> {
    recognize_image_bytes(&read_input(path, MAX_IMAGE_BYTES)?, language)
}

pub fn recognize_image_bytes(bytes: &[u8], language: &str) -> Result<Vec<Line>, Error> {
    validate_language(language)?;
    let size = image_size(bytes)?;
    let deadline = Instant::now() + MAX_PROCESS_TIME;
    if let Some(engine) = NativeOcr::configured(language)? {
        return engine.recognize(bytes, size, deadline);
    }
    let work = tempfile::tempdir()?;
    let path = work.path().join("image");
    fs::write(&path, bytes)?;
    recognize_file(&path, work.path(), size, language, deadline)
}

/// Rasterizes the visible PDF pages in Rust and recognizes the text from their pixels.
pub fn read_scanned_pdf(path: &Path, language: &str) -> Result<Document, Error> {
    read_scanned_pdf_with_pages(path, language, |_, _, _| {})
}

/// Reports whether a PDF projection has pages without extractable text.
pub fn needs_pdf_ocr(document: &Document) -> bool {
    document.format == Format::Pdf
        && !document
            .sections
            .iter()
            .flat_map(|section| &section.blocks)
            .any(|block| matches!(block, Block::Paragraph(text) if !text.trim().is_empty()))
}

/// Shares each rendered page and its OCR regions with a comparison view.
pub fn read_scanned_pdf_with_pages(
    path: &Path,
    language: &str,
    rendered_page: impl FnMut(usize, &[u8], &[Line]),
) -> Result<Document, Error> {
    validate_language(language)?;
    let bytes = read_input(path, MAX_FILE_BYTES)?;
    read_scanned_pdf_bytes(bytes, language, rendered_page)
}

pub(crate) fn read_scanned_pdf_bytes(
    bytes: Vec<u8>,
    language: &str,
    mut rendered_page: impl FnMut(usize, &[u8], &[Line]),
) -> Result<Document, Error> {
    validate_language(language)?;
    let pdf = RasterDocument::open(bytes)?;
    let pages = pdf.page_count();
    if pages > MAX_OCR_PAGES {
        return Err(Error::Unsupported("PDF OCR is limited to 64 pages."));
    }
    let deadline = Instant::now() + MAX_OCR_TIME;
    let native = NativeOcr::configured(language)?;
    let workspace = if native.is_none() {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let mut sections = Vec::with_capacity(pages);
    let mut remaining_text = 16 << 20;
    for page in 1..=pages {
        crate::cancellation::checkpoint()?;
        if Instant::now() >= deadline {
            return Err(Error::Unsupported(
                "The OCR operation exceeded its time limit.",
            ));
        }
        let image = pdf.page_png(page, PDF_RASTER_DPI)?;
        let size = image_size(&image)?;
        let page_deadline = deadline.min(Instant::now() + MAX_PROCESS_TIME);
        let lines = if let Some(engine) = &native {
            engine.recognize(&image, size, page_deadline)?
        } else {
            let directory = workspace
                .as_ref()
                .expect("external OCR has a workspace")
                .path();
            let path = directory.join("page.png");
            fs::write(&path, &image)?;
            recognize_file(&path, directory, size, language, page_deadline)?
        };
        rendered_page(page, &image, &lines);
        let text = lines
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n");
        if text.len() > remaining_text {
            return Err(Error::Unsupported(
                "Recognized text exceeds the document output limit.",
            ));
        }
        remaining_text -= text.len();
        sections.push(Section {
            title: Some(format!("Page {page}")),
            blocks: if text.is_empty() {
                vec![]
            } else {
                vec![Block::Paragraph(text)]
            },
        });
    }
    Ok(Document {
        format: Format::Pdf,
        sections,
    })
}

/// Returns a bounded PNG for an individual PDF review page.
pub fn rasterize_pdf_page(path: &Path, page: usize) -> Result<Vec<u8>, Error> {
    RasterDocument::open(read_input(path, MAX_FILE_BYTES)?)?.page_png(page, PDF_RASTER_DPI)
}

pub(crate) fn inspect_pdf(bytes: &[u8]) -> Result<usize, Error> {
    inspect_pdf_with(bytes, |_| Ok(()))
}

pub(crate) fn inspect_raster_pdf(bytes: &[u8]) -> Result<usize, Error> {
    inspect_pdf_with(bytes, crate::pdf::validate_raster_visibility)
}

fn inspect_pdf_with(
    bytes: &[u8],
    extra: impl FnOnce(&lopdf::Document) -> Result<(), Error>,
) -> Result<usize, Error> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(Error::Unsupported("Expected a PDF document."));
    }
    let pdf =
        lopdf::Document::load_mem(bytes).map_err(|error| Error::InvalidDocument(error.into()))?;
    if pdf.is_encrypted() {
        return Err(Error::Unsupported("This PDF is encrypted."));
    }
    crate::pdf::reject_unapplied_redactions(&pdf)?;
    let pages = pdf.page_iter().take(8_001).count();
    if pages == 0 || pages > 8_000 {
        return Err(Error::Unsupported("The PDF page count is unsupported."));
    }
    extra(&pdf)?;
    Ok(pages)
}

fn validate_language(language: &str) -> Result<(), Error> {
    if language.len() > 128
        || !language.split('+').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
        })
    {
        return Err(Error::InvalidInput(
            "OCR language must be a Tesseract language code such as eng or jpn+eng.",
        ));
    }
    Ok(())
}

fn image_size(bytes: &[u8]) -> Result<(u32, u32), Error> {
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(Error::Unsupported("OCR images are limited to 32 MiB."));
    }
    image_dimensions::dimensions(bytes)
        .filter(|&(w, h)| w != 0 && h != 0 && u64::from(w) * u64::from(h) <= MAX_IMAGE_PIXELS)
        .ok_or(Error::Unsupported(
            "OCR requires a PNG, JPEG, GIF or BMP within the pixel limit.",
        ))
}

fn recognize_file(
    path: &Path,
    directory: &Path,
    size: (u32, u32),
    language: &str,
    deadline: Instant,
) -> Result<Vec<Line>, Error> {
    let mut command = Command::new("tesseract");
    command
        .arg(path)
        .args(["stdout", "-l", language, "tsv"])
        .env("OMP_THREAD_LIMIT", "2");
    let output = run(command, directory, deadline)?;
    let tsv = std::str::from_utf8(&output.stdout)
        .map_err(|error| Error::InvalidDocument(error.into()))?;
    parse_tsv(tsv, size)
}

fn run(mut command: Command, directory: &Path, deadline: Instant) -> Result<Output, Error> {
    crate::cancellation::checkpoint()?;
    let deadline = deadline.min(Instant::now() + MAX_PROCESS_TIME);
    let stdout = directory.join("provider.stdout");
    let stderr = directory.join("provider.stderr");
    let name = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW for the desktop host.
    }
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Error::InvalidDocument(format!("{name} was not found on PATH.").into())
        } else {
            error.into()
        }
    })?;
    let status = loop {
        let size_limit_exceeded = |path, cap| fs::metadata(path).is_ok_and(|file| file.len() > cap);
        let oversized =
            size_limit_exceeded(&stdout, MAX_TSV_BYTES) || size_limit_exceeded(&stderr, 64 << 10);
        let interrupted = crate::cancellation::checkpoint().err().map(Error::from);
        if let Some(error) = interrupted.or_else(|| {
            (oversized || Instant::now() >= deadline).then_some(Error::Unsupported(
                "The OCR provider exceeded its time or output limit.",
            ))
        }) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
    };
    let stderr = read_input(&stderr, 64 << 10)?;
    if !status.success() {
        return Err(Error::InvalidDocument(
            format!(
                "{name} failed ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            )
            .into(),
        ));
    }
    Ok(Output {
        status,
        stdout: read_input(&stdout, MAX_TSV_BYTES)?,
        stderr,
    })
}

fn parse_tsv(tsv: &str, size: (u32, u32)) -> Result<Vec<Line>, Error> {
    let mut rows = tsv.lines();
    let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";
    if rows.next() != Some(header) {
        return Err(Error::InvalidDocument(
            "Invalid Tesseract TSV header.".into(),
        ));
    }
    let invalid = || Error::InvalidDocument("Invalid Tesseract word record.".into());
    let mut lines: Vec<Line> = Vec::new();
    let mut last = None;
    for row in rows.filter(|row| row.starts_with("5\t")) {
        let fields: Vec<_> = row.splitn(12, '\t').collect();
        if fields.len() != 12 {
            return Err(invalid());
        }
        let text = fields[11].trim();
        if text.is_empty() {
            continue;
        }
        let mut id = [0u32; 4];
        let mut rect = [0u32; 4];
        for (target, value) in id
            .iter_mut()
            .zip(&fields[1..5])
            .chain(rect.iter_mut().zip(&fields[6..10]))
        {
            *target = value.parse().map_err(|_| invalid())?;
        }
        let [x, y, width, height] = rect;
        let right = x
            .checked_add(width)
            .filter(|right| *right <= size.0)
            .ok_or_else(invalid)?;
        let bottom = y
            .checked_add(height)
            .filter(|bottom| *bottom <= size.1)
            .ok_or_else(invalid)?;
        if let Some(line) = lines.last_mut().filter(|_| last == Some(id)) {
            line.width = (line.x + line.width).max(right) - line.x.min(x);
            line.height = (line.y + line.height).max(bottom) - line.y.min(y);
            line.x = line.x.min(x);
            line.y = line.y.min(y);
            line.text.push(' ');
            line.text.push_str(text);
        } else {
            lines.push(Line {
                text: text.to_owned(),
                x,
                y,
                width,
                height,
            });
            last = Some(id);
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_words_in_document_order_and_preserves_bounding_region() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\r\n\
                   5\t1\t1\t1\t1\t1\t10\t12\t15\t8\t95\t日本\r\n\
                   5\t1\t1\t1\t1\t2\t2\t8\t6\t18\t95\t語\r\n\
                   5\t1\t1\t1\t2\t1\t22\t50\t49\t8\t95\tTest";
        let lines = parse_tsv(tsv, (100, 100)).unwrap();
        assert_eq!(
            lines[0],
            Line {
                text: "日本 語".into(),
                x: 2,
                y: 8,
                width: 23,
                height: 18
            }
        );
        assert_eq!(lines[1].text, "Test");
        assert!(parse_tsv(tsv, (15, 100)).is_err());
        assert!(parse_tsv("invalid", (100, 100)).is_err());
    }

    #[test]
    fn reject_bad_inputs_before_invoking_any_provider() {
        assert!(validate_language("jpn+eng").is_ok());
        for value in ["", "eng+-l", "eng+", "eng/test", "eng\0"] {
            assert!(validate_language(value).is_err());
        }
        assert!(recognize_image_bytes(b"invalid", "eng").is_err());
        assert!(inspect_pdf(b"PNG").is_err());
    }
}
