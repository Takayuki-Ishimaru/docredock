use super::super::{invalid, name, Matrix};
use super::Rect;
use crate::Error;
use hayro::kurbo::Shape;
use hayro_font::{FontCache, FontGlyph, FontResolverFn, StandardFont};
use lopdf::{Dictionary, Document, Object};
use std::sync::{Arc, OnceLock};

#[path = "pdf_standard_widths.rs"]
mod standard;
#[path = "pdf_symbolic_ink.rs"]
mod symbolic;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Advance(pub(super) f64, pub(super) f64);

impl Advance {
    pub(super) fn add(&mut self, other: Self) {
        self.0 += other.0;
        self.1 += other.1;
    }

    fn scaled(self, scale: f64) -> Self {
        let a = self.0 * scale;
        let b = self.1 * scale;
        Self(a.min(b), a.max(b))
    }
}

enum Widths<'a> {
    Simple {
        first: usize,
        values: &'a [Object],
        ink: Option<Box<[symbolic::Ink; 256]>>,
    },
    Standard {
        family: usize,
        standard_quotes: bool,
    },
    Courier,
    Cid {
        spans: Vec<CidSpan<'a>>,
        default: f64,
    },
}

struct CidSpan<'a> {
    first: u16,
    last: u16,
    widths: CidWidths<'a>,
}

enum CidWidths<'a> {
    Range(f64),
    Array(&'a [Object]),
}

pub(super) struct Metrics<'a> {
    em_box: Rect,
    widths: Widths<'a>,
}

impl<'a> Metrics<'a> {
    fn glyph_bounds(&self, code: u16) -> Option<Rect> {
        if let Widths::Simple { ink: Some(ink), .. } = &self.widths {
            return match ink.get(usize::from(code)) {
                Some(symbolic::Ink::Bounds(bounds)) => Some(*bounds),
                Some(symbolic::Ink::Whitespace) => None,
                _ => Some(self.em_box),
            };
        }
        let Widths::Standard { family, .. } = self.widths else {
            return Some(self.em_box);
        };
        // These codes have the same glyph mapping in the supported ASCII encodings.
        if !u8::try_from(code).is_ok_and(|code| code.is_ascii_alphanumeric()) {
            return Some(self.em_box);
        }
        static OUTLINES: [OnceLock<[Option<Rect>; 128]>; 8] = [const { OnceLock::new() }; 8];
        let outlines = OUTLINES[family].get_or_init(|| {
            let standard = [
                StandardFont::Helvetica,
                StandardFont::HelveticaBold,
                StandardFont::HelveticaOblique,
                StandardFont::HelveticaBoldOblique,
                StandardFont::TimesRoman,
                StandardFont::TimesBold,
                StandardFont::TimesItalic,
                StandardFont::TimesBoldItalic,
            ][family];
            let cache = FontCache::new();
            let resolver: FontResolverFn = Arc::new(move |_| Some(standard.get_font_data()));
            let Some(font) = cache.standard_font(standard, &resolver) else {
                return [None; 128];
            };
            std::array::from_fn(|code| {
                if !(code as u8).is_ascii_alphanumeric() {
                    return None;
                }
                let code = code as u32;
                let FontGlyph::Outline(glyph) = font.glyph(font.map_code(code), code) else {
                    return None;
                };
                let outline = glyph.outline();
                if outline.is_empty() {
                    return None;
                }
                let bounds = outline.bounding_box();
                // The bundled Standard-14 glyph outlines are the ones used by the
                // native renderer. Keep a small envelope for outline rounding.
                Some(
                    Rect([
                        bounds.x0 / 1000.0,
                        bounds.y0 / 1000.0,
                        bounds.x1 / 1000.0,
                        bounds.y1 / 1000.0,
                    ])
                    .expanded(0.01),
                )
            })
        });
        Some(outlines[usize::from(code)].unwrap_or(self.em_box))
    }

    pub(super) fn new(pdf: &'a Document, font: &'a Dictionary) -> Option<Self> {
        let subtype = font.get_deref(b"Subtype", pdf).ok()?.as_name().ok()?;
        if subtype == b"Type0"
            && font.get_deref(b"Encoding", pdf).ok()?.as_name().ok()? == b"Identity-H"
        {
            return Self::cid(pdf, font);
        }
        if !matches!(subtype, b"Type1" | b"TrueType" | b"MMType1") || font.has(b"FontMatrix") {
            return None;
        }
        if font.has(b"Widths") {
            let first =
                usize::try_from(font.get_deref(b"FirstChar", pdf).ok()?.as_i64().ok()?).ok()?;
            let values = font.get_deref(b"Widths", pdf).ok()?.as_array().ok()?;
            return Some(Self {
                em_box: font_bbox(pdf, font)?,
                widths: Widths::Simple {
                    first,
                    values,
                    ink: (subtype == b"TrueType")
                        .then(|| symbolic::embedded_ink(pdf, font))
                        .flatten(),
                },
            });
        }
        // A font descriptor can name a substitute or embedded program. Use
        // standard built-in advances only for the implicit Type 1 fonts.
        if subtype != b"Type1" || font.has(b"FontDescriptor") {
            return None;
        }
        let encoding = font.get_deref(b"Encoding", pdf).ok();
        let standard_quotes = match encoding {
            None => true,
            Some(Object::Name(encoding)) => match encoding.as_slice() {
                b"StandardEncoding" => true,
                b"WinAnsiEncoding" | b"MacRomanEncoding" => false,
                _ => return None,
            },
            _ => return None,
        };
        let widths = Widths::Standard {
            family: match name(font, b"BaseFont")? {
                b"Helvetica" => 0,
                b"Helvetica-Bold" => 1,
                b"Helvetica-Oblique" => 2,
                b"Helvetica-BoldOblique" => 3,
                b"Times-Roman" => 4,
                b"Times-Bold" => 5,
                b"Times-Italic" => 6,
                b"Times-BoldItalic" => 7,
                b"Courier" | b"Courier-Bold" | b"Courier-Oblique" | b"Courier-BoldOblique" => {
                    return Some(Self {
                        em_box: Rect([-0.35, -0.35, 1.25, 1.15]),
                        widths: Widths::Courier,
                    });
                }
                _ => return None,
            },
            standard_quotes,
        };
        Some(Self {
            em_box: Rect([-0.35, -0.35, 1.25, 1.15]),
            widths,
        })
    }

    fn cid(pdf: &'a Document, font: &'a Dictionary) -> Option<Self> {
        let descendants = font
            .get_deref(b"DescendantFonts", pdf)
            .ok()?
            .as_array()
            .ok()?;
        let [font] = descendants.as_slice() else {
            return None;
        };
        let font = pdf.dereference(font).ok()?.1.as_dict().ok()?;
        if !matches!(
            name(font, b"Subtype"),
            Some(b"CIDFontType0" | b"CIDFontType2")
        ) {
            return None;
        }
        let default = if font.has(b"DW") {
            f64::from(font.get_deref(b"DW", pdf).ok()?.as_float().ok()?)
        } else {
            1000.0
        };
        let mut spans = Vec::new();
        if font.has(b"W") {
            let mut widths = font.get_deref(b"W", pdf).ok()?.as_array().ok()?.iter();
            while let Some(first) = widths.next() {
                if spans.len() == 4096 {
                    return None;
                }
                let first = u16::try_from(first.as_i64().ok()?).ok()?;
                let next = pdf.dereference(widths.next()?).ok()?.1;
                let (last, widths) = if let Object::Array(values) = next {
                    let offset = u16::try_from(values.len().checked_sub(1)?).ok()?;
                    (first.checked_add(offset)?, CidWidths::Array(values))
                } else {
                    let last = u16::try_from(next.as_i64().ok()?).ok()?;
                    if last < first {
                        return None;
                    }
                    let value = f64::from(widths.next()?.as_float().ok()?);
                    (last, CidWidths::Range(value))
                };
                spans.push(CidSpan {
                    first,
                    last,
                    widths,
                });
            }
            spans.sort_unstable_by_key(|span| span.first);
            if spans
                .windows(2)
                .any(|window| window[0].last >= window[1].first)
            {
                return None;
            }
        }
        Some(Self {
            em_box: font_bbox(pdf, font)?,
            widths: Widths::Cid { spans, default },
        })
    }

    fn width(&self, character: u16) -> Option<Advance> {
        let width = match &self.widths {
            Widths::Simple { first, values, .. } => {
                let index = usize::from(character).checked_sub(*first)?;
                f64::from(values.get(index)?.as_float().ok()?)
            }
            Widths::Standard {
                family,
                standard_quotes,
            } => {
                let index = match u8::try_from(character).ok()? {
                    b'\'' if *standard_quotes => 95,
                    b'`' if *standard_quotes => 96,
                    32..=126 => usize::from(character - 32),
                    _ => return Some(Advance(0.0, 2.0)),
                };
                f64::from(standard::ASCII_WIDTHS[*family][index])
            }
            Widths::Courier => 600.0,
            Widths::Cid { spans, default } => {
                let index = spans.partition_point(|span| span.last < character);
                match spans.get(index).filter(|span| span.first <= character) {
                    Some(CidSpan {
                        widths: CidWidths::Range(width),
                        ..
                    }) => *width,
                    Some(CidSpan {
                        first,
                        widths: CidWidths::Array(values),
                        ..
                    }) => f64::from(values[usize::from(character - first)].as_float().ok()?),
                    None => *default,
                }
            }
        };
        (width.is_finite() && width >= 0.0).then_some(Advance(width / 1000.0, width / 1000.0))
    }
}

fn font_bbox(pdf: &Document, font: &Dictionary) -> Option<Rect> {
    let desc = font
        .get_deref(b"FontDescriptor", pdf)
        .ok()?
        .as_dict()
        .ok()?;
    let font_box = desc.get_deref(b"FontBBox", pdf).ok()?.as_array().ok()?;
    let em_box = Rect::from_array(font_box)
        .ok()?
        .mapped(Matrix([0.001, 0.0, 0.0, 0.001, 0.0, 0.0]))
        .ok()?;
    (!em_box.is_empty()).then_some(em_box)
}

#[derive(Clone, Copy)]
pub(super) struct Spacing {
    pub(super) size: f64,
    pub(super) horizontal: f64,
    pub(super) character: f64,
    pub(super) word: f64,
}

pub(super) fn measure(
    metrics: &Metrics<'_>,
    spacing: Spacing,
    mut advance: Advance,
    parts: &[Object],
    rise: f64,
) -> Result<Option<(Advance, Option<Rect>)>, Error> {
    let mut bounds: Option<Rect> = None;
    let scale_x = spacing.size * spacing.horizontal;
    let local = Matrix([scale_x, 0.0, 0.0, spacing.size, 0.0, rise]);
    let bytes_per_glyph = if matches!(metrics.widths, Widths::Cid { .. }) {
        2
    } else {
        1
    };
    for part in parts {
        if let Object::String(bytes, _) = part {
            if bytes.len() % bytes_per_glyph != 0 {
                return Ok(None);
            }
            for character in bytes.chunks_exact(bytes_per_glyph) {
                let character = if let [high, low] = character {
                    u16::from_be_bytes([*high, *low])
                } else {
                    u16::from(character[0])
                };
                if let Some(ink) = metrics.glyph_bounds(character) {
                    let [left, bottom, right, top] = ink.mapped(local)?.0;
                    let character_bounds = Rect([advance.0 + left, bottom, advance.1 + right, top]);
                    if let Some(prior) = &mut bounds {
                        *prior = prior.union(character_bounds);
                    } else {
                        bounds = Some(character_bounds);
                    }
                }
                let Some(mut width) = metrics.width(character).map(|width| width.scaled(scale_x))
                else {
                    return Ok(None);
                };
                let extra = (spacing.character
                    + if bytes_per_glyph == 1 && character == u16::from(b' ') {
                        spacing.word
                    } else {
                        0.0
                    })
                    * spacing.horizontal;
                width.add(Advance(extra, extra));
                advance.add(width);
            }
        } else {
            let adjustment = -f64::from(part.as_float().map_err(invalid)?) / 1000.0 * scale_x;
            advance.add(Advance(adjustment, adjustment));
        }
    }
    if !advance.0.is_finite() || !advance.1.is_finite() {
        return Ok(None);
    }
    Ok(Some((advance, bounds)))
}
