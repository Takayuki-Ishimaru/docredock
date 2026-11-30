use std::{
    fmt::Write,
    io::{self, Cursor},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{
    codecs::png::PngEncoder, metadata::Orientation, DynamicImage, ExtendedColorType, ImageDecoder,
    ImageEncoder, ImageFormat, ImageReader, Limits,
};

use super::{drawing, Frame, Xml, MAX_SVG_BYTES, REL_NS};
use crate::{image_dimensions, model::BoxError};

pub(crate) const MAX_PICTURE_BYTES: usize = 8 << 20;
const MAX_PICTURE_PIXELS: u64 = 16_777_216;
const MAX_PICTURE_EDGE: u32 = 16_384;

pub(crate) enum AssetRequest<'a> {
    Chart(&'a str),
    Model3d(&'a str),
    Picture {
        relationship: &'a str,
        owner: Option<&'a str>,
    },
    SmartArt(&'a str),
    SmartArtModel {
        data: &'a str,
        layout: &'a str,
    },
}

pub(crate) enum Asset {
    Chart(String),
    Model3d(Vec<u8>),
    Picture(Vec<u8>),
    SmartArt { part: String, xml: String },
    SmartArtModel { data: String, layout: String },
}

pub(super) fn relationship<'a>(node: Xml<'a, '_>, attribute: &str) -> Option<&'a str> {
    REL_NS
        .iter()
        .find_map(|namespace| node.attribute((*namespace, attribute)))
        .filter(|value| !value.is_empty() && value.len() <= 256)
}

pub(super) enum PictureMask {
    Rectangle,
    Ellipse,
    RoundRectangle(f64),
}

impl PictureMask {
    fn contains(&self, x: f64, y: f64, frame: Frame) -> bool {
        match *self {
            Self::Rectangle => true,
            Self::Ellipse => {
                let xn = (x - frame.width / 2.0) / (frame.width / 2.0);
                let yn = (y - frame.height / 2.0) / (frame.height / 2.0);
                xn * xn + yn * yn <= 1.0
            }
            Self::RoundRectangle(radius) if radius > 0.0 => {
                let dx = (x - x.clamp(radius, frame.width - radius)).abs();
                let dy = (y - y.clamp(radius, frame.height - radius)).abs();
                dx * dx + dy * dy <= radius * radius
            }
            Self::RoundRectangle(_) => true,
        }
    }
}

pub(super) enum PictureState {
    Rendered,
    Invisible,
    Unsupported,
}

pub(super) fn opacity(fill: Xml<'_, '_>) -> Option<f64> {
    let blip = drawing(fill, "blip")?;
    let mut alpha = None;
    for node in blip.children().filter(|node| node.is_element()) {
        if super::is_element(node, super::DRAWING_NS, "extLst") {
            continue;
        }
        if !super::is_element(node, super::DRAWING_NS, "alphaModFix") || alpha.is_some() {
            return None;
        }
        alpha = Some(match node.attribute("amt") {
            None => 1.0,
            Some(value) => percent(value).filter(|value| (0.0..=1.0).contains(value))?,
        });
    }
    Some(alpha.unwrap_or(1.0))
}

pub(super) fn write_picture(
    out: &mut String,
    bytes: &[u8],
    fill: Xml<'_, '_>,
    frame: Frame,
    mask: PictureMask,
) -> Result<PictureState, BoxError> {
    use PictureState::*;
    let Some(opacity) = opacity(fill) else {
        return Ok(Unsupported);
    };
    if opacity == 0.0 || frame.width == 0.0 || frame.height == 0.0 {
        return Ok(Invisible);
    }
    let Some((format, (width, height))) = raster(bytes) else {
        return Ok(Unsupported);
    };
    if drawing(fill, "tile").is_some() {
        return Ok(Unsupported);
    }
    let Some(source) = rectangle(drawing(fill, "srcRect")) else {
        return Ok(Unsupported);
    };
    let Some(destination) =
        rectangle(drawing(fill, "stretch").and_then(|node| drawing(node, "fillRect")))
    else {
        return Ok(Unsupported);
    };
    let [dx, dy, dw, dh] = destination;
    let [sx, sy, sw, sh] = source;
    let (left, top) = (
        (sx * f64::from(width)).ceil() as u32,
        (sy * f64::from(height)).ceil() as u32,
    );
    let (right, bottom) = (
        ((sx + sw) * f64::from(width) + 1e-10).floor() as u32,
        ((sy + sh) * f64::from(height) + 1e-10).floor() as u32,
    );
    let (visible_w, visible_h) = (right.saturating_sub(left), bottom.saturating_sub(top));
    if visible_w == 0 || visible_h == 0 || right > width || bottom > height {
        return Ok(Unsupported);
    }
    let Some(pixels) = decode(bytes, format, (width, height)) else {
        return Ok(Unsupported);
    };
    let mut visible =
        image::imageops::crop_imm(&pixels, left, top, visible_w, visible_h).to_image();
    drop(pixels);
    let mut has_visible_pixel = false;
    for (x, y, pixel) in visible.enumerate_pixels_mut() {
        let x = (dx + (f64::from(x) + 0.5) / f64::from(visible_w) * dw) * frame.width;
        let y = (dy + (f64::from(y) + 0.5) / f64::from(visible_h) * dh) * frame.height;
        let alpha = if matches!(mask, PictureMask::Rectangle) || mask.contains(x, y, frame) {
            (f64::from(pixel[3]) * opacity).round() as u8
        } else {
            0
        };
        if alpha > 0 {
            pixel[3] = alpha;
            has_visible_pixel = true;
        } else {
            pixel.0.fill(0);
        }
    }
    if !has_visible_pixel {
        return Ok(Invisible);
    }
    if write_png(
        out,
        &visible,
        [
            dx * frame.width,
            dy * frame.height,
            dw * frame.width,
            dh * frame.height,
        ],
        "picture",
    )? {
        Ok(Rendered)
    } else {
        Ok(Unsupported)
    }
}

pub(super) fn decode_raster(bytes: &[u8]) -> Option<(image::RgbaImage, ImageFormat)> {
    let (format, dimensions) = raster(bytes)?;
    Some((decode(bytes, format, dimensions)?, format))
}

fn decode(bytes: &[u8], format: ImageFormat, dimensions: (u32, u32)) -> Option<image::RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PICTURE_EDGE);
    limits.max_image_height = Some(MAX_PICTURE_EDGE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    // Presentation coordinates always refer to unrotated raster pixels.
    if !matches!(decoder.orientation(), Ok(Orientation::NoTransforms)) {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?;
    (dimensions == (image.width(), image.height())).then(|| image.into_rgba8())
}

pub(super) fn write_rgba(
    out: &mut String,
    image: &image::RgbaImage,
    frame: Frame,
    kind: &'static str,
) -> Result<bool, BoxError> {
    write_png(out, image, [0.0, 0.0, frame.width, frame.height], kind)
}

fn write_png(
    out: &mut String,
    image: &image::RgbaImage,
    [x, y, width, height]: [f64; 4],
    kind: &'static str,
) -> Result<bool, BoxError> {
    let mut encoded = BoundedPng {
        bytes: Vec::new(),
        size_limit: MAX_SVG_BYTES.saturating_sub(out.len() + 512) / 4 * 3,
    };
    if PngEncoder::new(&mut encoded)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .is_err()
    {
        return Ok(false);
    }
    write!(
        out,
        r#"<image data-docredock-kind="{kind}" x="{x:.3}" y="{y:.3}" width="{width:.3}" height="{height:.3}" preserveAspectRatio="none" href="data:image/png;base64,"#,
    )?;
    STANDARD.encode_string(encoded.bytes, out);
    out.push_str(r#"" />"#);
    Ok(true)
}

struct BoundedPng {
    bytes: Vec<u8>,
    size_limit: usize,
}

impl io::Write for BoundedPng {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.len().saturating_add(self.bytes.len()) > self.size_limit {
            return Err(io::Error::other(
                "Visible PNG exceeds the slide SVG size limit",
            ));
        }
        self.bytes.extend_from_slice(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn rectangle(node: Option<Xml<'_, '_>>) -> Option<[f64; 4]> {
    let offset = |attribute| match node.and_then(|node| node.attribute(attribute)) {
        None => Some(0.0),
        Some(value) => percent(value).filter(|value| (0.0..=1.0).contains(value)),
    };
    let (left, top, right, bottom) = (offset("l")?, offset("t")?, offset("r")?, offset("b")?);
    let (width, height) = (1.0 - left - right, 1.0 - top - bottom);
    (width >= 0.000_1 && height >= 0.000_1).then_some([left, top, width, height])
}

fn percent(value: &str) -> Option<f64> {
    let (value, scale) = value
        .strip_suffix('%')
        .map_or((value, 100_000.0), |value| (value, 100.0));
    let value = value.parse::<f64>().ok()? / scale;
    value.is_finite().then_some(value)
}

fn raster(bytes: &[u8]) -> Option<(ImageFormat, (u32, u32))> {
    if bytes.len() > MAX_PICTURE_BYTES {
        return None;
    }
    let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        ImageFormat::Jpeg
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ImageFormat::Gif
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        ImageFormat::WebP
    } else {
        return None;
    };
    let (w, h) = if format == ImageFormat::WebP {
        webp_dimensions(bytes)?
    } else {
        image_dimensions::dimensions(bytes)?
    };
    (w > 0
        && h > 0
        && w <= MAX_PICTURE_EDGE
        && h <= MAX_PICTURE_EDGE
        && u64::from(w) * u64::from(h) <= MAX_PICTURE_PIXELS)
        .then_some((format, (w, h)))
}

fn webp_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let payload = data.get(20..)?;
    let le_u24 = |start| {
        let b: [u8; 3] = payload.get(start..start + 3)?.try_into().ok()?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], 0]))
    };
    let le_u16 = |start| {
        Some(u16::from_le_bytes(
            payload.get(start..start + 2)?.try_into().ok()?,
        ))
    };
    match data.get(12..16)? {
        b"VP8X" => Some((le_u24(4)? + 1, le_u24(7)? + 1)),
        b"VP8 " if payload.get(3..6)? == b"\x9d\x01\x2a" => Some((
            u32::from(le_u16(6)? & 0x3fff),
            u32::from(le_u16(8)? & 0x3fff),
        )),
        b"VP8L" if payload.first() == Some(&0x2f) => {
            let fields = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?);
            Some(((fields & 0x3fff) + 1, ((fields >> 14) & 0x3fff) + 1))
        }
        _ => None,
    }
}
