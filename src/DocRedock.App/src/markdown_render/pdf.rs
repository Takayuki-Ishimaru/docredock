use super::{
    assets::Picture,
    blocks::{pictures, rendered_lines, Block, LineKind},
    invalid, Options,
};
use crate::Error;
use lopdf::{
    content::{Content, Operation},
    dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat,
};
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
};

mod font;

const PAGE_WIDTH: f32 = 595.28;
const PAGE_HEIGHT: f32 = 841.89;
const MARGIN: f32 = 52.0;
const MAX_PAGES: usize = 1000;

struct Line {
    text: String,
    size: f32,
    leading: f32,
}

enum Item<'a> {
    Line(Line),
    Picture(&'a Picture),
}

pub(super) fn write(
    output: &mut File,
    blocks: &[Block],
    options: &Options<'_>,
) -> Result<(), Error> {
    let items = logical_items(blocks);
    let characters = items
        .iter()
        .filter_map(|item| match item {
            Item::Line(line) => Some(line),
            Item::Picture(_) => None,
        })
        .flat_map(|line| line.text.chars())
        .collect::<BTreeSet<_>>();
    let font =
        font::EmbeddedFont::resolve(&characters, options.font_path, options.font_face_index)?;
    let width = |character| {
        font.as_ref().map_or_else(
            || helvetica_advance(character),
            |font| font.advance(character),
        )
    };
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let mut children = Vec::new();
    let mut operations = Vec::new();
    let mut y = PAGE_HEIGHT - MARGIN;
    let mut x_objects = Dictionary::new();
    let mut installed = HashSet::new();
    for item in items {
        crate::cancellation::checkpoint()?;
        let line = match item {
            Item::Line(line) => line,
            Item::Picture(picture) => {
                let raster = &picture.raster;
                let (width, height) = raster.fit(
                    ((PAGE_WIDTH - 2.0 * MARGIN) * 100.0) as u32,
                    ((PAGE_HEIGHT - 2.0 * MARGIN - 8.0) * 100.0) as u32,
                    75,
                );
                let (width, height) = (width as f32 / 100.0, height as f32 / 100.0);
                if y - height < MARGIN {
                    write_page(&mut document, pages, &mut children, &mut operations)?;
                    y = PAGE_HEIGHT - MARGIN;
                }
                let image = format!("Image{}", raster.id);
                if installed.insert(raster.id) {
                    x_objects.set(image.as_bytes(), install_image(&mut document, picture)?);
                }
                operations.extend([
                    Operation::new("q", vec![]),
                    Operation::new(
                        "cm",
                        vec![
                            width.into(),
                            0.into(),
                            0.into(),
                            height.into(),
                            MARGIN.into(),
                            (y - height).into(),
                        ],
                    ),
                    Operation::new("Do", vec![Object::Name(image.into_bytes())]),
                    Operation::new("Q", vec![]),
                ]);
                y -= height + 8.0;
                continue;
            }
        };
        for text in wrap(&line.text, (PAGE_WIDTH - 2.0 * MARGIN) / line.size, width) {
            if y - line.leading < MARGIN {
                write_page(&mut document, pages, &mut children, &mut operations)?;
                y = PAGE_HEIGHT - MARGIN;
            }
            if !text.is_empty() {
                let text = font.as_ref().map_or_else(
                    || Object::string_literal(text.as_bytes().to_vec()),
                    |font| Object::String(font.encode(text), StringFormat::Hexadecimal),
                );
                operations.extend([
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), line.size.into()]),
                    Operation::new(
                        "Tm",
                        vec![
                            1.into(),
                            0.into(),
                            0.into(),
                            1.into(),
                            MARGIN.into(),
                            (y - line.size).into(),
                        ],
                    ),
                    Operation::new("Tj", vec![text]),
                    Operation::new("ET", vec![]),
                ]);
            }
            y -= line.leading;
        }
    }
    write_page(&mut document, pages, &mut children, &mut operations)?;
    let font = match font {
        Some(font) => font.install(&mut document),
        None => document.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        ),
    };
    let mut resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    if !x_objects.is_empty() {
        resources.set("XObject", x_objects);
    }
    let resources = document.add_object(resources);
    let count = children.len() as i64;
    document.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => children,
            "Count" => count,
            "MediaBox" => vec![0.into(), 0.into(), PAGE_WIDTH.into(), PAGE_HEIGHT.into()],
            "Resources" => resources,
        }
        .into(),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    if let Some(title) = options.title {
        let info = document.add_object(dictionary! { "Title" => pdf_string(title) });
        document.trailer.set("Info", info);
    }
    document.compress();
    document.save_to(output)?;
    Ok(())
}

fn install_image(document: &mut Document, picture: &Picture) -> Result<ObjectId, Error> {
    let raster = &picture.raster;
    let pixels = image::load_from_memory_with_format(&raster.png, image::ImageFormat::Png)
        .map_err(invalid)?
        .into_rgba8();
    let mut rgb = Vec::with_capacity(pixels.as_raw().len() / 4 * 3);
    let mut alpha = Vec::with_capacity(pixels.as_raw().len() / 4);
    let mut transparent = false;
    for pixel in pixels.pixels() {
        rgb.extend_from_slice(&pixel.0[..3]);
        alpha.push(pixel.0[3]);
        transparent |= pixel.0[3] != 255;
    }
    let mut fields = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => raster.width,
        "Height" => raster.height, "BitsPerComponent" => 8,
    };
    if transparent {
        let mut mask_fields = fields.clone();
        mask_fields.set("ColorSpace", "DeviceGray");
        let mut mask = Stream::new(mask_fields, alpha);
        mask.compress().map_err(invalid)?;
        let mask = document.add_object(mask);
        fields.set("SMask", mask);
    }
    fields.set("ColorSpace", "DeviceRGB");
    let mut stream = Stream::new(fields, rgb);
    stream.compress().map_err(invalid)?;
    Ok(document.add_object(stream))
}

fn pdf_string(value: &str) -> Object {
    let mut bytes = vec![0xfe, 0xff];
    bytes.extend(value.encode_utf16().flat_map(u16::to_be_bytes));
    Object::String(bytes, StringFormat::Hexadecimal)
}

fn logical_items(blocks: &[Block]) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    for block in blocks {
        if let Block::Picture(picture) = block {
            items.push(Item::Picture(picture));
            continue;
        }
        let size = match block {
            Block::Line(LineKind::Heading(level), _) => 24.0 - f32::from(*level) * 1.5,
            Block::Code(_) => 10.0,
            _ => 11.5,
        };
        let leading = size * 1.45;
        for raw in rendered_lines(block) {
            let mut text = String::with_capacity(raw.len());
            for character in raw.chars() {
                match character {
                    '\t' => text.push_str("    "),
                    c if c.is_control() => text.push(' '),
                    c => text.push(c),
                }
            }
            items.push(Item::Line(Line {
                text,
                size,
                leading,
            }));
        }
        items.extend(pictures(block).map(Item::Picture));
        items.push(Item::Line(Line {
            text: String::new(),
            size,
            leading: 5.0,
        }));
    }
    items
}

fn helvetica_advance(character: char) -> f32 {
    // These conservative bounds avoid clipping Base14 text while keeping
    // short English paragraphs on one visual line.
    match character {
        ' ' | '.' | ',' | 'i' | 'l' | 'I' | ':' | ';' | '!' | '\'' | '|' => 0.32,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.95,
        'A'..='Z' => 0.76,
        _ => 0.61,
    }
}

fn wrap(mut input: &str, max_advance: f32, advance: impl Fn(char) -> f32) -> Vec<&str> {
    if input.is_empty() {
        return vec![""];
    }
    let mut result = Vec::new();
    while !input.is_empty() {
        let mut used = 0.0;
        let mut break_at = input.len();
        let mut white = None;
        for (index, character) in input.char_indices() {
            used += advance(character);
            if used > max_advance && index != 0 {
                break_at = white.filter(|position| *position != 0).unwrap_or(index);
                break;
            }
            if character == ' ' {
                white = Some(index);
            }
        }
        result.push(input[..break_at].trim_end_matches(' '));
        input = input[break_at..].trim_start_matches(' ');
    }
    result
}

fn write_page(
    document: &mut Document,
    parent: ObjectId,
    children: &mut Vec<Object>,
    operations: &mut Vec<Operation>,
) -> Result<(), Error> {
    if children.len() == MAX_PAGES {
        return Err(Error::Unsupported("The generated PDF exceeds 1000 pages."));
    }
    let content = Content {
        operations: std::mem::take(operations),
    }
    .encode()
    .map_err(invalid)?;
    let content = document.add_object(Stream::new(dictionary! {}, content));
    children.push(Object::Reference(document.add_object(dictionary! {
        "Type" => "Page", "Parent" => parent, "Contents" => content,
    })));
    Ok(())
}
