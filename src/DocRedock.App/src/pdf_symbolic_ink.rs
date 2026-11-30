use super::Rect;
use lopdf::{Dictionary, Document};
use std::borrow::Cow;
use ttf_parser::{Face, GlyphId, OutlineBuilder, PlatformId, Tag};

const FONT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Ink {
    Unverified,
    Whitespace,
    Bounds(Rect),
}

struct Outline;

impl OutlineBuilder for Outline {
    fn move_to(&mut self, _x: f32, _y: f32) {}
    fn line_to(&mut self, _x: f32, _y: f32) {}
    fn quad_to(&mut self, _x1: f32, _y1: f32, _x: f32, _y: f32) {}
    fn curve_to(&mut self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _x: f32, _y: f32) {}
    fn close(&mut self) {}
}

fn has_empty_glyph_record(face: &Face<'_>, id: GlyphId) -> Option<bool> {
    let raw = face.raw_face();
    let head = raw.table(Tag::from_bytes(b"head"))?;
    let length = raw.table(Tag::from_bytes(b"glyf"))?.len();
    let locations = raw.table(Tag::from_bytes(b"loca"))?;
    let format = i16::from_be_bytes(head.get(50..52)?.try_into().ok()?);
    let offset = |id: usize| match format {
        0 => Some(
            usize::from(u16::from_be_bytes(
                locations.get(id * 2..id * 2 + 2)?.try_into().ok()?,
            )) * 2,
        ),
        1 => usize::try_from(u32::from_be_bytes(
            locations.get(id * 4..id * 4 + 4)?.try_into().ok()?,
        ))
        .ok(),
        _ => None,
    };
    let start = offset(usize::from(id.0))?;
    let end = offset(usize::from(id.0) + 1)?;
    (start <= end && end <= length).then_some(start == end)
}

pub(super) fn embedded_ink(pdf: &Document, font: &Dictionary) -> Option<Box<[Ink; 256]>> {
    if font.has(b"Encoding") {
        return None;
    }
    let descriptor = font
        .get_deref(b"FontDescriptor", pdf)
        .ok()?
        .as_dict()
        .ok()?;
    let flags = descriptor.get_deref(b"Flags", pdf).ok()?.as_i64().ok()?;
    if flags & (4 | 32) != 4 {
        return None;
    }
    let stream = descriptor
        .get_deref(b"FontFile2", pdf)
        .ok()?
        .as_stream()
        .ok()?;
    if stream.dict.has(b"F") {
        return None;
    }
    let data = if stream.dict.has(b"Filter") {
        Cow::Owned(stream.decompressed_content_with_limit(FONT_LIMIT).ok()?)
    } else {
        if stream.content.len() > FONT_LIMIT {
            return None;
        }
        Cow::Borrowed(&stream.content[..])
    };
    let face = Face::parse(&data, 0).ok()?;
    if face.is_variable() || face.tables().glyf.is_none() {
        return None;
    }
    let subtables = face.tables().cmap?.subtables;
    if subtables.len() != 1 {
        return None;
    }
    let table = subtables.get(0)?;
    if table.platform_id != PlatformId::Macintosh || table.encoding_id != 0 {
        return None;
    }
    // The renderer maps a symbolic font's one-byte PDF codes directly through
    // this cmap. ToUnicode affects extraction but cannot change the actual ink.
    let scale = 1.0 / f64::from(face.units_per_em());
    let space = font
        .get_font_encoding_with_limit(pdf, FONT_LIMIT)
        .ok()
        .is_some_and(|encoding| {
            let mut text = String::new();
            encoding.write_to_string(b" ", &mut text).is_ok() && text == " "
        });
    Some(Box::new(std::array::from_fn(|index| {
        let Some(glyph) = table.glyph_index(index as u32).filter(|glyph| glyph.0 != 0) else {
            return Ink::Unverified;
        };
        if index == usize::from(b' ') && space && has_empty_glyph_record(&face, glyph) == Some(true)
        {
            return Ink::Whitespace;
        }
        face.outline_glyph(glyph, &mut Outline)
            .map_or(Ink::Unverified, |b| {
                Ink::Bounds(
                    Rect([
                        f64::from(b.x_min) * scale,
                        f64::from(b.y_min) * scale,
                        f64::from(b.x_max) * scale,
                        f64::from(b.y_max) * scale,
                    ])
                    .expanded(scale),
                )
            })
    })))
}
