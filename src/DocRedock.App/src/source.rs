use crate::{
    checked_sheet_selection, image_dimensions, ocr, office, open_office, pdf_source,
    read_document_bytes, read_document_bytes_with_sheets, read_input, Error, Format,
    MAX_FILE_BYTES,
};
use serde_json::{json, Value};
use std::{
    io::{Cursor, Read, Write},
    path::Path,
};

const MAX_SELECTED_PART: u64 = 32 << 20;
const MAX_IMAGE_INLINE: usize = 5 << 20;
const MAX_CATALOG: usize = 2_000;

pub enum Selector<'a> {
    Inventory,
    Part(&'a str),
    Image(&'a str, Option<&'a str>),
    Node(&'a str),
    Sheet(&'a str, Option<&'a str>),
    Slide(usize),
    Page(usize),
}

pub struct Source {
    pub data: Value,
    pub image: Option<Image>,
}

pub struct Image {
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy)]
enum ImageDelivery<'a> {
    Automatic,
    Temporary,
    Save {
        source: &'a Path,
        output: &'a Path,
        overwrite: bool,
    },
}

pub fn read(
    file: &Path,
    selector: Selector<'_>,
    allow_pdf: bool,
    offset: usize,
    max_chars: usize,
) -> Result<Source, Error> {
    read_requested(
        file,
        selector,
        allow_pdf,
        offset,
        max_chars,
        ImageDelivery::Automatic,
    )
}

/// Reads a selector and saves any image to the requested destination or a new temporary file.
pub fn read_with_saved_image(
    file: &Path,
    selector: Selector<'_>,
    allow_pdf: bool,
    offset: usize,
    max_chars: usize,
    output: Option<(&Path, bool)>,
) -> Result<Source, Error> {
    let delivery = if let Some((output, overwrite)) = output {
        if !matches!(selector, Selector::Image(..) | Selector::Part(_)) {
            return Err(Error::InvalidInput(
                "An output file requires --image or an image part.",
            ));
        }
        ImageDelivery::Save {
            source: file,
            output,
            overwrite,
        }
    } else {
        ImageDelivery::Temporary
    };
    read_requested(file, selector, allow_pdf, offset, max_chars, delivery)
}

fn read_requested(
    file: &Path,
    selector: Selector<'_>,
    allow_pdf: bool,
    offset: usize,
    max_chars: usize,
    delivery: ImageDelivery<'_>,
) -> Result<Source, Error> {
    if !(1..=200_000).contains(&max_chars) {
        return Err(Error::InvalidInput("Source max_chars is out of range."));
    }
    let bytes = read_input(file, MAX_FILE_BYTES)?;
    if let Selector::Node(node) = selector {
        if node.starts_with("n_") && !bytes.starts_with(b"%PDF-") {
            return crate::legacy_source_node::read(&bytes, node, offset, max_chars);
        }
        return read_node(&bytes, allow_pdf, node, offset, max_chars);
    }
    if bytes.starts_with(b"%PDF-") {
        if !allow_pdf {
            return Err(Error::Unsupported("PDF input requires --allow-pdf."));
        }
        return read_pdf(&bytes, selector, offset, max_chars);
    }
    let (mut archive, format) = open_office(&bytes)?;
    let mut result = match selector {
        Selector::Inventory => {
            let mut parts = archive
                .file_names()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| Error::InvalidDocument(error.into()))?;
            parts.sort_unstable();
            let mut result = json!({
                "format": format.as_str(), "kind": "inventory",
                "parts": &parts[..parts.len().min(MAX_CATALOG)],
                "parts_truncated": parts.len() > MAX_CATALOG,
            });
            match format {
                Format::Pptx => {
                    let slides = office::source_slides(archive).map_err(Error::InvalidDocument)?;
                    result["slide_count"] = json!(slides.len());
                }
                Format::Xlsx => {
                    result["sheets"] =
                        office::source_sheet_names(archive).map_err(Error::InvalidDocument)?;
                }
                _ => (),
            }
            Ok(data(result))
        }
        Selector::Part(part) => {
            read_part(&mut archive, part, false, None, offset, max_chars, delivery)
        }
        Selector::Image(part, language) => read_part(
            &mut archive,
            part,
            true,
            language,
            offset,
            max_chars,
            delivery,
        ),
        Selector::Slide(number) if format == Format::Pptx => {
            let paths = office::source_slides(archive.clone()).map_err(Error::InvalidDocument)?;
            let path = number
                .checked_sub(1)
                .and_then(|index| paths.get(index))
                .ok_or(Error::InvalidInput("Slide number is out of range."))?;
            let mut result = read_part(
                &mut archive,
                path,
                false,
                None,
                offset,
                max_chars,
                ImageDelivery::Automatic,
            )?;
            result.data["kind"] = json!("slide");
            result.data["slide"] = json!(number);
            Ok(result)
        }
        Selector::Sheet(name, range) if format == Format::Xlsx => {
            let mut result =
                office::source_sheet(archive, name, range).map_err(Error::InvalidDocument)?;
            result["kind"] = json!("sheet");
            Ok(data(result))
        }
        _ => Err(Error::Unsupported(
            "This selector is unavailable for the selected format.",
        )),
    }?;
    result.data["format"] = json!(format.as_str());
    Ok(result)
}

fn data(data: Value) -> Source {
    Source { data, image: None }
}

fn read_node(
    bytes: &[u8],
    allow_pdf: bool,
    node: &str,
    offset: usize,
    max_chars: usize,
) -> Result<Source, Error> {
    if node.starts_with("ocr-p") {
        return Err(Error::Unsupported(
            "Read the PDF page listed in the package to verify the OCR projection node.",
        ));
    }
    let index = |value: &str| value.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    let (section, block) = node
        .strip_prefix('s')
        .and_then(|id| id.split_once("-b"))
        .and_then(|(s, b)| Some((index(s)?, index(b)?)))
        .ok_or(Error::InvalidInput(
            "Expected a Rust projection node such as s1-b1.",
        ))?;
    let workbook_sheet = if bytes.starts_with(b"%PDF-") {
        None
    } else {
        let (archive, format) = open_office(bytes)?;
        if format == Format::Xlsx {
            let inventory = office::source_sheet_names(archive).map_err(Error::InvalidDocument)?;
            let name = inventory
                .as_array()
                .into_iter()
                .flatten()
                .filter(|sheet| sheet["hidden"] == false)
                .nth(section)
                .and_then(|sheet| sheet["name"].as_str())
                .ok_or(Error::InvalidInput("Unknown projection worksheet."))?;
            Some(name.to_owned())
        } else {
            None
        }
    };
    let (document, section) = if let Some(sheet) = workbook_sheet {
        let selection = checked_sheet_selection(&[sheet])?;
        (
            read_document_bytes_with_sheets(bytes, allow_pdf, &selection)?,
            0,
        )
    } else {
        (read_document_bytes(bytes, allow_pdf)?, section)
    };
    let section = document
        .sections
        .get(section)
        .ok_or(Error::InvalidInput("Unknown projection section."))?;
    let block = section
        .blocks
        .get(block)
        .ok_or(Error::InvalidInput("Unknown projection block."))?;
    let mut markdown = String::new();
    crate::render::write_block(&mut markdown, block)?;
    let result = window(&markdown, offset, max_chars)?;
    Ok(data(
        json!({"kind": "node", "format": document.format.as_str(), "node_id": node,
            "section": section.title, "markdown": result.0, "content": result.0,
            "offset": offset, "next_offset": result.1, "total_chars": markdown.encode_utf16().count()}),
    ))
}

fn read_pdf(
    bytes: &[u8],
    selector: Selector<'_>,
    offset: usize,
    max_chars: usize,
) -> Result<Source, Error> {
    if matches!(selector, Selector::Inventory) {
        let pages = ocr::inspect_pdf(bytes)?;
        return Ok(data(
            json!({"format": "pdf", "kind": "inventory", "page_count": pages}),
        ));
    }
    let Selector::Page(page) = selector else {
        return Err(Error::Unsupported("Choose a page to read PDF source text."));
    };
    pdf_source::read_page(bytes, page, offset, max_chars).map(data)
}

fn read_part(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    part: &str,
    image_only: bool,
    language: Option<&str>,
    offset: usize,
    max_chars: usize,
    delivery: ImageDelivery<'_>,
) -> Result<Source, Error> {
    let part = part.strip_prefix('/').unwrap_or(part);
    if part.len() > 2_048
        || part.contains(['\\', ':', '\0'])
        || part
            .split('/')
            .any(|s| s.is_empty() || matches!(s, "." | ".."))
    {
        return Err(Error::InvalidInput("Invalid Office part name."));
    }
    let entry = archive
        .by_name(part)
        .map_err(|error| Error::InvalidDocument(error.into()))?;
    if !entry.is_file() || entry.is_symlink() || entry.size() > MAX_SELECTED_PART {
        return Err(Error::InvalidInput(
            "Office part is not an eligible regular file.",
        ));
    }
    let mut bytes = Vec::new();
    entry.take(MAX_SELECTED_PART + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SELECTED_PART {
        return Err(Error::Unsupported(
            "The selected Office part exceeds 32 MiB.",
        ));
    }
    if let Some(mime) = image_mime(&bytes) {
        if offset != 0 {
            return Err(Error::InvalidInput(
                "Image selectors do not accept a text offset.",
            ));
        }
        let size = image_dimensions::dimensions(&bytes);
        let ocr = language.map(|language| match ocr::recognize_image_bytes(&bytes, language) {
            Ok(lines) => json!({"available": true, "lines": lines.iter().map(ocr::Line::json).collect::<Vec<_>>() }),
            Err(error) => json!({"available": false, "error": error.to_string()}),
        });
        let inline_type = matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        );
        let returned = matches!(delivery, ImageDelivery::Automatic)
            && inline_type
            && bytes.len() <= MAX_IMAGE_INLINE;
        let mut image = json!({
            "kind": "image", "part": part, "media_type": mime, "byte_count": bytes.len(),
            "width": size.map(|size| size.0), "height": size.map(|size| size.1),
            "image_returned": returned, "ocr": ocr,
            "image": {
                "id": part, "media_type": mime, "size": bytes.len(),
                "width": size.map(|size| size.0), "height": size.map(|size| size.1),
            },
        });
        if let ImageDelivery::Save {
            source,
            output,
            overwrite,
        } = delivery
        {
            let output = std::path::absolute(output)?;
            crate::write_output(source, &output, overwrite, &bytes)?;
            image["saved_path"] = json!(output.to_string_lossy());
        } else if !returned {
            let suffix = match mime {
                "image/png" => ".png",
                "image/jpeg" => ".jpg",
                "image/gif" => ".gif",
                "image/webp" => ".webp",
                "image/bmp" => ".bmp",
                "image/tiff" => ".tiff",
                _ => ".image",
            };
            let mut file = tempfile::Builder::new()
                .prefix("docredock-image-")
                .suffix(suffix)
                .tempfile()?;
            file.write_all(&bytes)?;
            let (_, path) = file.keep().map_err(|error| Error::Io(error.error))?;
            image["saved_path"] = json!(path.to_string_lossy());
            if matches!(delivery, ImageDelivery::Automatic) {
                image["reason"] = json!(if inline_type {
                    "too_large"
                } else {
                    "unsupported_media_type"
                });
            }
        }
        return Ok(Source {
            data: image,
            image: returned.then_some(Image {
                mime_type: mime,
                bytes,
            }),
        });
    }
    if image_only || matches!(delivery, ImageDelivery::Save { .. }) {
        return Err(Error::Unsupported(
            "The selected part is not a supported image.",
        ));
    }
    // An explicit part selector returns stored source. Default inventory returns names only.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::Unsupported("Selected part is not UTF-8 text."))?;
    if text.contains('\0') {
        return Err(Error::Unsupported("Selected part is not a text file."));
    }
    let result = window(text, offset, max_chars)?;
    Ok(data(
        json!({"kind": "part", "part": part, "text": result.0, "content": result.0,
            "offset": offset, "next_offset": result.1, "total_chars": text.encode_utf16().count()}),
    ))
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        Some("image/bmp")
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Some("image/tiff")
    } else {
        None
    }
}

pub(crate) fn window(
    value: &str,
    offset: usize,
    limit: usize,
) -> Result<(&str, Option<usize>), Error> {
    let mut units = 0;
    let mut start = None;
    for (cursor, character) in value.char_indices() {
        if units == offset {
            start = Some(cursor);
        }
        if let Some(start) = start {
            if units - offset + character.len_utf16() > limit {
                if units == offset {
                    return Err(Error::InvalidInput(
                        "Increase max_chars to read the next Unicode character.",
                    ));
                }
                return Ok((&value[start..cursor], Some(units)));
            }
        }
        units += character.len_utf16();
    }
    if let Some(start) = start {
        Ok((&value[start..], None))
    } else if units == offset {
        Ok(("", None))
    } else {
        Err(Error::InvalidInput(
            "Source offset is out of range or inside a Unicode character.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::window;

    #[test]
    fn text_windows_stay_within_the_utf16_limit() {
        assert_eq!(window("A🦀B", 0, 2).unwrap(), ("A", Some(1)));
        assert!(window("A🦀B", 1, 1).is_err());
        assert!(window("A🦀B", 2, 2).is_err());
        assert_eq!(window("A🦀B", 1, 2).unwrap(), ("🦀", Some(3)));
        assert_eq!(window("A🦀B", 3, 1).unwrap(), ("B", None));
    }
}
