use crate::{ocr::Line, read_input, Error};
use ocrs_cjk::{ImageSource, OcrEngine, OcrEngineParams, TextItem};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_MODEL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ALPHABET_BYTES: u64 = 1024 * 1024;
const MAX_WORDS: usize = 10_000;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;

pub(crate) struct NativeOcr(OcrEngine);

impl NativeOcr {
    pub(crate) fn configured(language: &str) -> Result<Option<Self>, Error> {
        let Some(root) = std::env::var_os("DOCREDOCK_OCR_MODELS") else {
            return Ok(None);
        };
        if root.is_empty() {
            return Err(Error::InvalidInput("DOCREDOCK_OCR_MODELS is empty."));
        }
        let directory = PathBuf::from(root).join(language);
        let detection = model(&directory, "text-detection")?;
        let recognition = model(&directory, "text-recognition")?;
        let alphabet =
            match read_input(&directory.join("alphabet.txt"), MAX_ALPHABET_BYTES) {
                Ok(bytes) => {
                    let alphabet = String::from_utf8(bytes).map_err(invalid)?;
                    let mut characters = String::new();
                    for line in alphabet.lines() {
                        let mut chars = line.chars();
                        let ch = chars.next().filter(|ch| !ch.is_control()).ok_or(
                            Error::InvalidInput("An OCR alphabet row needs one character."),
                        )?;
                        if chars.next().is_some() {
                            return Err(Error::InvalidInput(
                                "An OCR alphabet row needs one character.",
                            ));
                        }
                        characters.push(ch);
                    }
                    if characters.is_empty() {
                        return Err(Error::InvalidInput("The OCR alphabet is empty."));
                    }
                    Some(characters)
                }
                Err(Error::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound && language == "eng" =>
                {
                    None
                }
                Err(error) => return Err(error),
            };
        OcrEngine::new(OcrEngineParams {
            detection_model: Some(detection),
            recognition_model: Some(recognition),
            alphabet,
            ..Default::default()
        })
        .map(|engine| Some(Self(engine)))
        .map_err(invalid)
    }

    pub(crate) fn recognize(
        &self,
        bytes: &[u8],
        size: (u32, u32),
        deadline: Instant,
    ) -> Result<Vec<Line>, Error> {
        check_time(deadline)?;
        let rgba = image::load_from_memory(bytes)
            .map_err(invalid)?
            .into_rgba8();
        if rgba.dimensions() != size {
            return Err(Error::InvalidInput(
                "OCR image dimensions changed while decoding.",
            ));
        }
        let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
        for pixel in rgba.pixels() {
            let alpha = u32::from(pixel[3]);
            for value in &pixel.0[..3] {
                rgb.push(((u32::from(*value) * alpha + 255 * (255 - alpha) + 127) / 255) as u8);
            }
        }
        let source = ImageSource::from_bytes(&rgb, size).map_err(invalid)?;
        let input = self.0.prepare_input(source).map_err(invalid)?;
        let words = self.0.detect_words(&input).map_err(invalid)?;
        if words.len() > MAX_WORDS {
            return Err(Error::Unsupported("OCR detected too many regions."));
        }
        check_time(deadline)?;
        let lines = self.0.find_text_lines(&input, &words);
        let text = self.0.recognize_text(&input, &lines).map_err(invalid)?;
        check_time(deadline)?;
        let mut result = Vec::new();
        let mut remaining = MAX_TEXT_BYTES;
        for line in text.into_iter().flatten() {
            let text = line.to_string();
            remaining = remaining
                .checked_sub(text.len())
                .ok_or(Error::Unsupported("OCR text exceeds the per-image limit."))?;
            let bounds = line.bounding_rect();
            let left = (bounds.left().max(0) as u32).min(size.0);
            let top = (bounds.top().max(0) as u32).min(size.1);
            let right = (bounds.right().max(0) as u32).min(size.0);
            let bottom = (bounds.bottom().max(0) as u32).min(size.1);
            if right > left && bottom > top && !text.trim().is_empty() {
                result.push(Line {
                    text,
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                });
            }
        }
        Ok(result)
    }
}

fn model(directory: &Path, name: &str) -> Result<rten::Model, Error> {
    for extension in ["rten", "onnx"] {
        let path = directory.join(format!("{name}.{extension}"));
        match read_input(&path, MAX_MODEL_BYTES) {
            Ok(bytes) => return rten::Model::load(bytes).map_err(invalid),
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(Error::InvalidDocument(
        format!(
            "OCR model '{name}' is missing in '{}'.",
            directory.display()
        )
        .into(),
    ))
}

fn check_time(deadline: Instant) -> Result<(), Error> {
    crate::cancellation::checkpoint()?;
    if Instant::now() >= deadline {
        Err(Error::Unsupported(
            "The OCR operation exceeded its time limit.",
        ))
    } else {
        Ok(())
    }
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::InvalidDocument(format!("Rust OCR: {error}").into())
}
