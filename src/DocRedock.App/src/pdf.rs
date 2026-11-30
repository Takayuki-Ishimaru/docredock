use crate::{
    pdf_source::{PositionedPage, Recorder},
    visual_inference::VisualInferenceMode,
    Block, Document, Error, Format, Section,
};
use lopdf::{Dictionary, Object};

#[path = "pdf_interpreter.rs"]
mod interpreter;
#[path = "pdf_visibility.rs"]
mod visibility;
pub(crate) use visibility::validate_raster_visibility;
use visibility::Layers;

const MAX_PAGES: usize = 8_000;
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn read(input: &[u8]) -> Result<Document, Error> {
    read_with_policy(input, VisualInferenceMode::NativeOnly, false).map(|(document, _)| document)
}

pub(crate) fn read_with_policy(
    input: &[u8],
    mode: VisualInferenceMode,
    include_hidden: bool,
) -> Result<(Document, bool), Error> {
    let pdf = load_text_pdf(input)?;
    let layers = Layers::load(&pdf)?;
    let pages = pdf.get_pages();
    if pages.len() > MAX_PAGES {
        return Err(Error::Unsupported(
            "The PDF has too many pages for text export.",
        ));
    }
    let mut sections = Vec::new();
    let mut remaining = MAX_TEXT_BYTES;
    let mut included_hidden = false;
    for (page, id) in pages {
        crate::cancellation::checkpoint()?;
        let content =
            interpreter::page_content(&pdf, &layers, id, remaining, None, mode, include_hidden)?;
        remaining -= content.text.len();
        included_hidden |= content.included_hidden;
        let mut blocks = Vec::new();
        let text = content.text.trim();
        if !text.is_empty() && !matches!(content.drawing, Some(Block::Table(_))) {
            blocks.push(Block::Paragraph(text.to_owned()));
        }
        blocks.extend(content.drawing);
        if !blocks.is_empty() {
            sections.push(Section {
                title: Some(format!("Page {page}")),
                blocks,
            });
        }
    }
    Ok((
        Document {
            format: Format::Pdf,
            sections,
        },
        included_hidden,
    ))
}

pub(crate) fn read_positioned_page(input: &[u8], page: usize) -> Result<PositionedPage, Error> {
    let page =
        u32::try_from(page).map_err(|_| Error::InvalidInput("PDF page number is out of range."))?;
    let pdf = load_text_pdf(input)?;
    let layers = Layers::load(&pdf)?;
    let pages = pdf.get_pages();
    if pages.len() > MAX_PAGES {
        return Err(Error::Unsupported(
            "The PDF has too many pages for text export.",
        ));
    }
    let page = *pages
        .get(&page)
        .ok_or(Error::InvalidInput("PDF page number is out of range."))?;
    let mut positions = Recorder::default();
    let text = interpreter::page_text(&pdf, &layers, page, MAX_TEXT_BYTES, Some(&mut positions))?;
    Ok(positions.finish(text))
}

fn load_text_pdf(input: &[u8]) -> Result<lopdf::Document, Error> {
    let pdf = lopdf::Document::load_mem(input).map_err(invalid)?;
    if pdf.is_encrypted() {
        return Err(Error::Unsupported("This PDF is encrypted."));
    }
    reject_unapplied_redactions(&pdf)?;
    for object in pdf.objects.values() {
        let dictionary = match object {
            Object::Dictionary(dictionary) => dictionary,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        if name(dictionary, b"Subtype") == Some(b"Redact") {
            return Err(Error::Unsupported(
                "PDF redaction annotations require the full converter.",
            ));
        }
    }

    Ok(pdf)
}

pub(crate) fn reject_unapplied_redactions(pdf: &lopdf::Document) -> Result<(), Error> {
    let mut remaining = 100_000usize;
    for (count, page) in pdf.page_iter().enumerate() {
        if count >= MAX_PAGES {
            return Err(Error::Unsupported("The PDF has too many pages."));
        }
        let dictionary = pdf.get_dictionary(page).map_err(invalid)?;
        if !dictionary.has(b"Annots") {
            continue;
        }
        let annotations = dictionary.get(b"Annots").map_err(invalid)?;
        let (_, annotations) = pdf.dereference(annotations).map_err(invalid)?;
        let annotations = annotations.as_array().map_err(invalid)?;
        remaining = remaining
            .checked_sub(annotations.len())
            .ok_or(Error::Unsupported("The PDF has too many annotations."))?;
        for annotation in annotations {
            let (_, annotation) = pdf.dereference(annotation).map_err(invalid)?;
            let subtype = annotation
                .as_dict()
                .and_then(|dict| dict.get(b"Subtype"))
                .map_err(invalid)?;
            if pdf
                .dereference(subtype)
                .map_err(invalid)?
                .1
                .as_name()
                .map_err(invalid)?
                == b"Redact"
            {
                return Err(Error::Unsupported(
                    "Apply PDF redaction annotations before conversion.",
                ));
            }
        }
    }
    Ok(())
}

fn name<'a>(dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dictionary.get(key).ok()?.as_name().ok()
}

#[derive(Clone, Copy)]
struct Matrix([f64; 6]);

impl Default for Matrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    fn shift(self, x: f64, y: f64) -> Self {
        let (x, y) = self.apply(x, y);
        let [a, b, c, d, _, _] = self.0;
        Self([a, b, c, d, x, y])
    }

    fn then(self, inner: Self) -> Self {
        let [a, b, c, d, e, f] = inner.0;
        let [p, q, r, s, _, _] = self.0;
        let (x, y) = self.apply(e, f);
        Self([
            p * a + r * b,
            q * a + s * b,
            p * c + r * d,
            q * c + s * d,
            x,
            y,
        ])
    }

    fn axis_aligned(self) -> bool {
        let [a, b, c, d, _, _] = self.0;
        (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0)
    }

    fn has_area(self) -> bool {
        let [a, b, c, d, _, _] = self.0;
        let determinant = a * d - b * c;
        determinant.is_finite() && determinant != 0.0
    }

    fn length_bound(self) -> f64 {
        let [a, b, c, d, _, _] = self.0;
        (a.abs() + c.abs()).max(b.abs() + d.abs())
    }

    fn largest_scale(self) -> f64 {
        let [a, b, c, d, _, _] = self.0;
        let left = a * a + b * b;
        let right = c * c + d * d;
        let cross = a * c + b * d;
        ((left + right + (left - right).hypot(2.0 * cross)) * 0.5).sqrt()
    }

    fn is_similarity(self) -> bool {
        let [a, b, c, d, _, _] = self.0;
        let max = (a * a + b * b).max(c * c + d * d);
        (a * c + b * d).abs() <= max * 1.0e-12
            && (a * a + b * b - c * c - d * d).abs() <= max * 1.0e-12
    }
}

fn numbers<const N: usize>(operands: &[Object]) -> Result<[f64; N], Error> {
    if operands.len() != N {
        return Err(malformed("Unexpected number of PDF coordinates."));
    }
    let mut result = [0.0; N];
    for (slot, operand) in result.iter_mut().zip(operands) {
        *slot = match operand {
            Object::Integer(value) => *value as f64,
            Object::Real(value) if value.is_finite() => f64::from(*value),
            _ => return Err(malformed("Invalid PDF coordinate.")),
        };
    }
    Ok(result)
}

fn newline(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

fn space(text: &mut String) {
    if text.ends_with(|ch: char| !ch.is_whitespace()) {
        text.push(' ');
    }
}

fn check_budget(text: &str, limit: usize) -> Result<(), Error> {
    if text.len() > limit {
        Err(Error::Unsupported("PDF text exceeds the export limit."))
    } else {
        Ok(())
    }
}

fn invalid(error: lopdf::Error) -> Error {
    Error::InvalidDocument(Box::new(error))
}

fn malformed(message: &'static str) -> Error {
    Error::InvalidDocument(message.into())
}
