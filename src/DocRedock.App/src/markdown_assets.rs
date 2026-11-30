use crate::{cancellation, html, render, restore::move_new_directory, Block, Document, Error};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    io::Cursor,
    path::{Path, PathBuf},
};

const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub struct Picture {
    png: Vec<u8>,
    alt: String,
    size: Option<(u32, u32)>,
    ocr_candidate: bool,
    recognized_text: Option<String>,
}

impl Picture {
    pub(crate) fn new(bytes: Vec<u8>, alt: String, dimensions: Option<(u32, u32)>) -> Option<Self> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let format = image::guess_format(&bytes).ok()?;
        if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            return None;
        }
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().ok()?;
        if decoder.orientation().ok()? != Orientation::NoTransforms {
            return None;
        }
        let mut raster = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
        for pixel in raster.pixels_mut().filter(|pixel| pixel[3] == 0) {
            pixel.0 = [0; 4];
        }
        let mut output = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(raster)
            .write_to(&mut output, ImageFormat::Png)
            .ok()?;
        let png = output.into_inner();
        if png.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let alt = alt.chars().take(1024).collect::<String>();
        let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
        let size = dimensions.filter(|&(width, height)| {
            width > 0 && width <= 100_000 && height > 0 && height <= 100_000
        });
        Some(Self {
            png,
            alt,
            size,
            ocr_candidate: false,
            recognized_text: None,
        })
    }

    pub fn alt(&self) -> &str {
        &self.alt
    }

    pub(crate) fn enable_ocr(&mut self) {
        self.ocr_candidate = true;
    }

    pub(crate) fn ocr_pixels(&self) -> Option<&[u8]> {
        self.ocr_candidate.then_some(&self.png)
    }

    pub(crate) fn set_recognized_text(&mut self, text: String) {
        self.recognized_text = Some(text);
    }

    pub(crate) fn markdown(&self, output: &mut String, href: &str) {
        if self.size.is_some() {
            self.write_html(output, |output| html::escape(output, href));
        } else {
            output.push_str("![");
            render::write_inline(output, &self.alt);
            output.push_str("](");
            output.push_str(href);
            output.push(')');
        }
        output.push_str("\n\n");
        if self.write_ocr(output) {
            output.push_str("\n\n");
        }
    }

    pub(crate) fn html(&self, output: &mut String) {
        self.write_html(output, |output| {
            output.push_str("data:image/png;base64,");
            STANDARD.encode_string(&self.png, output);
        });
        self.write_ocr(output);
    }

    fn write_ocr(&self, output: &mut String) -> bool {
        let Some(text) = &self.recognized_text else {
            return false;
        };
        output.push_str("<details class=\"ocr-extraction\">\n<summary>OCR</summary>\n<pre>");
        html::escape(output, text);
        output.push_str("</pre>\n</details>");
        true
    }

    fn write_html(&self, output: &mut String, src: impl FnOnce(&mut String)) {
        use std::fmt::Write;

        output.push_str("<img src=\"");
        src(output);
        output.push_str("\" alt=\"");
        html::escape(output, &self.alt);
        output.push('"');
        if let Some((width, height)) = self.size {
            write!(output, " width=\"{width}\" height=\"{height}\"").expect("writing to String");
        }
        output.push('>');
    }
}

pub(crate) fn filename(number: usize) -> String {
    format!("img-{number:04}.png")
}

pub(crate) struct AssetBundle<'a> {
    directory: PathBuf,
    pictures: Vec<&'a Picture>,
}

impl<'a> AssetBundle<'a> {
    pub(crate) fn plan(output: &Path, document: &'a Document) -> Result<Option<Self>, Error> {
        let pictures = document
            .sections
            .iter()
            .flat_map(|section| &section.blocks)
            .filter_map(|block| match block {
                Block::Picture(picture) => Some(picture),
                _ => None,
            })
            .collect::<Vec<_>>();
        if pictures.is_empty() {
            return Ok(None);
        }
        if pictures.len() > 256
            || pictures
                .iter()
                .map(|picture| picture.png.len())
                .sum::<usize>()
                > 128 * 1024 * 1024
        {
            return Err(Error::Unsupported(
                "The Markdown image assets exceed the output limit.",
            ));
        }
        let mut bundle = Self {
            directory: output.with_extension("assets"),
            pictures,
        };
        if bundle.directory.symlink_metadata().is_ok() && !bundle.matches_existing() {
            let mut digest = Sha256::new();
            for picture in &bundle.pictures {
                digest.update((picture.png.len() as u64).to_be_bytes());
                digest.update(&picture.png);
            }
            let identity = digest.finalize()[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            bundle.directory = output.with_extension(format!("assets-{identity}"));
        }
        Ok(Some(bundle))
    }

    pub(crate) fn link_prefix(&self) -> Result<String, Error> {
        use std::fmt::Write;

        let name = self
            .directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::InvalidInput(
                "The Markdown asset directory needs a Unicode file name.",
            ))?;
        let mut encoded = String::new();
        for unit in name.bytes() {
            if unit.is_ascii_alphanumeric() || matches!(unit, b'.' | b'-' | b'_') {
                encoded.push(char::from(unit));
            } else {
                write!(encoded, "%{unit:02X}").expect("writing to String");
            }
        }
        Ok(encoded)
    }

    pub(crate) fn publish(&self) -> Result<(), Error> {
        if self.matches_existing() {
            return Ok(());
        }
        let parent = self
            .directory
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = tempfile::Builder::new()
            .prefix(".docredock-images-")
            .tempdir_in(parent)?;
        for (index, picture) in self.pictures.iter().enumerate() {
            cancellation::checkpoint()?;
            fs::write(stage.path().join(filename(index + 1)), &picture.png)?;
        }
        cancellation::checkpoint()?;
        match move_new_directory(stage.path(), &self.directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if self.matches_existing() {
                    Ok(())
                } else {
                    Err(Error::Exists(self.directory.clone()))
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    fn matches_existing(&self) -> bool {
        if !self.directory.symlink_metadata().is_ok_and(|metadata| metadata.is_dir()) {
            return false;
        }
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return false;
        };
        let Ok(entries) = entries.take(self.pictures.len() + 1).collect::<io::Result<Vec<_>>>() else {
            return false;
        };
        entries.len() == self.pictures.len()
            && self.pictures.iter().enumerate().all(|(index, picture)| {
                let path = self.directory.join(filename(index + 1));
                path.symlink_metadata().is_ok_and(|metadata| {
                    metadata.is_file() && metadata.len() == picture.png.len() as u64
                }) && fs::read(path).is_ok_and(|contents| contents == picture.png)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(colors: &[u8]) -> Document {
        let blocks = colors
            .iter()
            .map(|color| {
                let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([*color, 0, 0, 255]));
                let mut bytes = Cursor::new(Vec::new());
                DynamicImage::ImageRgba8(image)
                    .write_to(&mut bytes, ImageFormat::Png)
                    .unwrap();
                Block::Picture(Picture::new(bytes.into_inner(), "Image".into(), None).unwrap())
            })
            .collect();
        Document {
            format: crate::Format::Docx,
            sections: vec![crate::Section { title: None, blocks }],
        }
    }

    #[test]
    fn reexport_never_links_to_assets_from_a_more_permissive_projection() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source.docx");
        fs::write(&source, b"source").unwrap();
        let output = temporary.path().join("report.md");
        crate::export_document_markdown_to(&source, &output, false, &document(&[1, 2])).unwrap();

        let (_, markdown) =
            crate::export_document_markdown_to(&source, &output, true, &document(&[1])).unwrap();
        let asset = markdown.split_once("](").unwrap().1.split_once(')').unwrap().0;
        let directory = temporary.path().join(asset).parent().unwrap().to_owned();
        assert_ne!(directory, output.with_extension("assets"));
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
        assert!(temporary.path().join(asset).is_file());
    }
}
