use super::mermaid;
use crate::{cancellation, ensure_output_can_be_replaced, read_input, restore::is_link, Error};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use resvg::{tiny_skia, usvg};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_MEDIA: usize = 64 * 1024 * 1024;
const MAX_PIXELS: usize = 8_000_000;
const MAX_TOTAL_PIXELS: usize = 20_000_000;
const MAX_IMAGES: usize = 128;
const MAX_PLACEMENTS: usize = 1024;
const MAX_SVG_BYTES: usize = 512 * 1024;

pub(super) struct Raster {
    pub id: usize,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    pub svg: Option<String>,
}

#[derive(Clone)]
pub(super) struct Picture {
    pub raster: Arc<Raster>,
    pub alt: String,
}

#[derive(Default)]
pub(super) struct Assets<'a> {
    root: Option<PathBuf>,
    output: Option<&'a Path>,
    inputs: HashSet<PathBuf>,
    images: HashMap<String, Option<Arc<Raster>>>,
    diagrams: HashMap<String, Option<Arc<Raster>>>,
    count: usize,
    bytes: usize,
    pixels: usize,
    placements: usize,
}

impl<'a> Assets<'a> {
    pub fn new(source: &Path, output: &'a Path) -> Result<Self, Error> {
        let source = fs::canonicalize(source)?;
        let root = source.parent().map(Path::to_owned);
        Ok(Self {
            root,
            output: Some(output),
            ..Self::default()
        })
    }

    pub fn protect_inputs(&self) -> Result<(), Error> {
        if let Some(output) = self.output {
            for input in &self.inputs {
                ensure_output_can_be_replaced(input, output)?;
            }
        }
        Ok(())
    }

    pub fn image(&mut self, source: &str) -> Result<Option<Arc<Raster>>, Error> {
        if let Some(cached) = self.images.get(source) {
            return self.place(cached.clone());
        }
        if self.images.len() == MAX_IMAGES || self.count == MAX_IMAGES {
            return Ok(None);
        }
        cancellation::checkpoint()?;
        let image = if source.starts_with("data:") {
            data_bytes(source).and_then(|(bytes, format)| decode(&bytes, Some(format)))
        } else if let Some(path) = self
            .root
            .as_deref()
            .and_then(|root| local_path(root, source))
        {
            if let Some(output) = self.output {
                ensure_output_can_be_replaced(&path, output)?;
            }
            self.inputs.insert(path.clone());
            let data = read_input(&path, MAX_INPUT);
            cancellation::checkpoint()?;
            data.ok().and_then(|data| {
                if path
                    .extension()
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case("svg"))
                {
                    decode_svg(&data)
                } else {
                    decode(&data, None)
                }
            })
        } else {
            None
        };
        let result = image.and_then(|(width, height, png)| self.store(width, height, png, None));
        self.images.insert(source.to_owned(), result.clone());
        self.place(result)
    }

    pub fn diagram(&mut self, source: &str) -> Result<Option<Arc<Raster>>, Error> {
        let source = source.trim();
        if let Some(cached) = self.diagrams.get(source) {
            return self.place(cached.clone());
        }
        if self.diagrams.len() == MAX_IMAGES || self.count == MAX_IMAGES {
            return Ok(None);
        }
        cancellation::checkpoint()?;
        let result = mermaid::render(source).ok().and_then(|diagram| {
            let (width, height) = diagram_size(diagram.width, diagram.height)?;
            let tree = svg_tree(&diagram.svg)?;
            let png = svg_png(&tree, width, height)?;
            self.store(width, height, png, Some(diagram.svg))
        });
        self.diagrams.insert(source.to_owned(), result.clone());
        self.place(result)
    }

    pub fn cached_diagram(&self, source: &str) -> Option<&Raster> {
        self.diagrams.get(source.trim())?.as_deref()
    }

    pub fn cached_image(&self, source: &str) -> Option<&Raster> {
        self.images.get(source)?.as_deref()
    }

    fn place(&mut self, raster: Option<Arc<Raster>>) -> Result<Option<Arc<Raster>>, Error> {
        if raster.is_some() {
            self.placements += 1;
            if self.placements > MAX_PLACEMENTS {
                return Err(Error::Unsupported(
                    "The Markdown image placement limit was exceeded.",
                ));
            }
        }
        Ok(raster)
    }

    fn store(
        &mut self,
        width: u32,
        height: u32,
        png: Vec<u8>,
        svg: Option<String>,
    ) -> Option<Arc<Raster>> {
        let pixels = pixel_count(width, height)?;
        let bytes = png.len().checked_add(svg.as_ref().map_or(0, String::len))?;
        if self.bytes.saturating_add(bytes) > MAX_MEDIA
            || self.pixels.saturating_add(pixels) > MAX_TOTAL_PIXELS
        {
            return None;
        }
        self.count += 1;
        self.bytes += bytes;
        self.pixels += pixels;
        Some(Arc::new(Raster {
            id: self.count,
            width,
            height,
            png,
            svg,
        }))
    }
}

fn local_path(root: &Path, value: &str) -> Option<PathBuf> {
    let decoded = percent_decode(value)?;
    if decoded.contains([':', '\\', '?', '#', '%'])
        || decoded.chars().any(char::is_control)
        || decoded.starts_with('/')
    {
        return None;
    }
    let mut path = root.to_owned();
    for component in decoded.split('/') {
        if component == "." {
            continue;
        }
        if matches!(component, "" | "..") || component.ends_with([' ', '.']) {
            return None;
        }
        path.push(component);
        if is_link(&fs::symlink_metadata(&path).ok()?) {
            return None;
        }
    }
    let canonical = fs::canonicalize(path).ok()?;
    (canonical.starts_with(root) && fs::metadata(&canonical).ok()?.is_file()).then_some(canonical)
}

fn percent_decode(value: &str) -> Option<String> {
    if value.len() > 4096 {
        return None;
    }
    let mut decoded = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(next) = bytes.next() {
        if next == b'%' {
            let high = (bytes.next()? as char).to_digit(16)? as u8;
            let low = (bytes.next()? as char).to_digit(16)? as u8;
            decoded.push((high << 4) | low);
        } else {
            decoded.push(next);
        }
    }
    String::from_utf8(decoded).ok()
}

fn data_bytes(value: &str) -> Option<(Vec<u8>, ImageFormat)> {
    let (mime, body) = value.split_once(',')?;
    let format = match mime {
        "data:image/png;base64" => ImageFormat::Png,
        "data:image/jpeg;base64" => ImageFormat::Jpeg,
        "data:image/gif;base64" => ImageFormat::Gif,
        "data:image/bmp;base64" => ImageFormat::Bmp,
        "data:image/webp;base64" => ImageFormat::WebP,
        _ => return None,
    };
    if body.len() as u64 > MAX_INPUT.div_ceil(3) * 4 {
        return None;
    }
    let data = STANDARD.decode(body).ok()?;
    (data.len() as u64 <= MAX_INPUT).then_some((data, format))
}

fn pixel_count(width: u32, height: u32) -> Option<usize> {
    let count = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
    (count > 0 && count <= MAX_PIXELS).then_some(count)
}

fn decode(data: &[u8], expected: Option<ImageFormat>) -> Option<(u32, u32, Vec<u8>)> {
    let format = image::guess_format(data).ok()?;
    if !matches!(
        format,
        ImageFormat::Bmp
            | ImageFormat::Gif
            | ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::WebP
    ) || expected.is_some_and(|expected| expected != format)
    {
        return None;
    }
    let (width, height) = ImageReader::with_format(Cursor::new(data), format)
        .into_dimensions()
        .ok()?;
    pixel_count(width, height)?;
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let (width, height) = (image.width(), image.height());
    pixel_count(width, height)?;
    let png = encode_png(&image)?;
    Some((width, height, png))
}

fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut buffer = Cursor::new(Vec::new());
    image.write_to(&mut buffer, ImageFormat::Png).ok()?;
    Some(buffer.into_inner())
}

fn diagram_size(width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let scale = (2000.0 / f64::from(width.max(height))).min(1.0);
    Some((
        (f64::from(width) * scale).round().max(1.0) as u32,
        (f64::from(height) * scale).round().max(1.0) as u32,
    ))
}

fn decode_svg(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if data.len() > MAX_SVG_BYTES {
        return None;
    }
    let svg = std::str::from_utf8(data).ok()?;
    let document = roxmltree::Document::parse_with_options(
        svg,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 16_384,
            ..roxmltree::ParsingOptions::default()
        },
    )
    .ok()?;
    const SVG: &str = "http://www.w3.org/2000/svg";
    if !document.root_element().has_tag_name((SVG, "svg"))
        || document
            .descendants()
            .any(|node| node.has_tag_name((SVG, "image")) || node.has_tag_name((SVG, "feImage")))
    {
        return None;
    }
    let tree = svg_tree(svg)?;
    let size = tree.size();
    let (width, height) = diagram_size(size.width().ceil() as u32, size.height().ceil() as u32)?;
    Some((width, height, svg_png(&tree, width, height)?))
}

fn svg_tree(svg: &str) -> Option<usvg::Tree> {
    use std::sync::OnceLock;
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let defaults = usvg::Options {
        fontdb: FONTS
            .get_or_init(|| {
                let mut fontdb = usvg::fontdb::Database::new();
                fontdb.load_system_fonts();
                let generic_families = [
                    "Noto Sans CJK JP",
                    "Yu Gothic",
                    "Meiryo",
                    "Segoe UI",
                    "Arial",
                    "DejaVu Sans",
                    "Liberation Sans",
                ];
                let sans = generic_families.into_iter().find(|family| {
                    fontdb
                        .query(&usvg::fontdb::Query {
                            families: &[usvg::fontdb::Family::Name(family)],
                            ..usvg::fontdb::Query::default()
                        })
                        .is_some()
                });
                if let Some(sans) = sans {
                    fontdb.set_sans_serif_family(sans);
                }
                Arc::new(fontdb)
            })
            .clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    usvg::Tree::from_str(svg, &defaults).ok()
}

fn svg_png(tree: &usvg::Tree, width: u32, height: u32) -> Option<Vec<u8>> {
    let size = tree.size();
    let transform = tiny_skia::Transform::from_scale(
        width as f32 / size.width(),
        height as f32 / size.height(),
    );
    let mut image = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(tree, transform, &mut image.as_mut());
    image.encode_png().ok()
}

impl Raster {
    pub fn fit(&self, max_width: u32, max_height: u32, units_per_pixel: u32) -> (u32, u32) {
        let width = self.width.saturating_mul(units_per_pixel);
        let height = self.height.saturating_mul(units_per_pixel);
        let scale = (f64::from(max_width) / f64::from(width))
            .min(f64::from(max_height) / f64::from(height))
            .min(1.0);
        (
            (f64::from(width) * scale).round().max(1.0) as u32,
            (f64::from(height) * scale).round().max(1.0) as u32,
        )
    }
}
