use super::{
    check_budget, invalid, malformed, name, newline, numbers, space,
    visibility::{dictionary, Layers, Path, Rect},
    Matrix, MAX_PAGE_BYTES,
};
use crate::{
    pdf_source::Recorder,
    visual_inference::{pdf_diagram, pdf_table, PdfPath, PdfText, VisualInferenceMode},
    Block, Error,
};
use lopdf::{content::Content, Dictionary, Document, Encoding, Object, ObjectId, Stream};
use std::collections::HashMap;

#[path = "pdf_text_geometry.rs"]
mod text_geometry;
use text_geometry::{Advance, Metrics, Spacing};

const MAX_NESTING: usize = 32;
const MAX_OPERATIONS: usize = 250_000;
const MAX_PAINT_CHECKS: usize = 2_000_000;

pub(super) fn page_text(
    pdf: &Document,
    layers: &Layers,
    page: ObjectId,
    limit: usize,
    positions: Option<&mut Recorder>,
) -> Result<String, Error> {
    page_content(
        pdf,
        layers,
        page,
        limit,
        positions,
        VisualInferenceMode::NativeOnly,
        false,
    )
    .map(|content| content.text)
}

pub(super) struct PageContent {
    pub(super) text: String,
    pub(super) drawing: Option<Block>,
    pub(super) included_hidden: bool,
}

pub(super) fn page_content(
    pdf: &Document,
    layers: &Layers,
    page: ObjectId,
    limit: usize,
    mut positions: Option<&mut Recorder>,
    mode: VisualInferenceMode,
    include_hidden: bool,
) -> Result<PageContent, Error> {
    let (clip, resources) = page_geometry(pdf, page)?;
    if let Some(positions) = positions.as_deref_mut() {
        positions.set_bounds(clip.0);
    }
    let mut interpreter = Interpreter {
        pdf,
        layers,
        events: Vec::new(),
        encodings: HashMap::new(),
        metrics: HashMap::new(),
        forms: Vec::new(),
        source_remaining: MAX_PAGE_BYTES,
        operations_remaining: MAX_OPERATIONS,
        paint_checks: MAX_PAINT_CHECKS,
        text_written: 0,
        text_limit: limit,
        has_nontext: false,
        has_hidden: false,
        visual_mode: mode,
        paths: Vec::new(),
        include_hidden,
        included_hidden: false,
    };
    let page = pdf.get_dictionary(page).map_err(invalid)?;
    if page.has(b"OC") {
        return Err(unsupported(
            "Optional-content rules on a PDF page are unsupported.",
        ));
    }
    let mut bytes = Vec::new();
    if page.has(b"Contents") {
        let object = page.get_deref(b"Contents", pdf).map_err(invalid)?;
        let chunks = if let Object::Array(chunks) = object {
            if chunks.len() > 4096 {
                return Err(unsupported("The PDF page has too many content streams."));
            }
            chunks.as_slice()
        } else {
            std::slice::from_ref(object)
        };
        for chunk in chunks {
            let stream = pdf
                .dereference(chunk)
                .map_err(invalid)?
                .1
                .as_stream()
                .map_err(invalid)?;
            bytes.extend(interpreter.read_stream(stream)?);
            if interpreter.source_remaining == 0 {
                return Err(unsupported("PDF content exceeds the per-page limit."));
            }
            interpreter.source_remaining -= 1;
            bytes.push(b'\n');
        }
    }
    interpreter.walk(&bytes, resources, Graphics::new(clip))?;
    interpreter.finish(positions)
}

#[derive(Clone, Copy)]
struct Graphics<'a> {
    transform: Matrix,
    clip: Rect,
    font: Option<&'a Dictionary>,
    font_size: f64,
    leading: f64,
    rise: f64,
    horizontal: f64,
    character: f64,
    word: f64,
    text_mode: i64,
    fill_alpha: f64,
    stroke_alpha: f64,
    fill_uncertain: bool,
    stroke_uncertain: bool,
    line_width: f64,
    miter_limit: f64,
    line_cap: u8,
    line_join: u8,
}

impl<'a> Graphics<'a> {
    fn new(clip: Rect) -> Self {
        Self {
            clip,
            font: None,
            font_size: 0.0,
            transform: Matrix::IDENTITY,
            leading: 0.0,
            rise: 0.0,
            horizontal: 1.0,
            character: 0.0,
            word: 0.0,
            text_mode: 0,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            fill_uncertain: false,
            stroke_uncertain: false,
            line_width: 1.0,
            miter_limit: 10.0,
            line_cap: 0,
            line_join: 0,
        }
    }

    fn paints_text(self) -> bool {
        self.font_size != 0.0
            && self.horizontal != 0.0
            && match self.text_mode {
                0 => self.fill_alpha > 0.0,
                1 => self.stroke_alpha > 0.0,
                2 => self.fill_alpha > 0.0 || self.stroke_alpha > 0.0,
                _ => false,
            }
    }

    fn intersect_clip(&mut self, clip: Rect) {
        self.clip = self.clip.intersection(clip);
    }

    fn has_solid_text_paint(self) -> bool {
        let fill = matches!(self.text_mode, 0 | 2) && self.fill_alpha > 0.0;
        let stroke = matches!(self.text_mode, 1 | 2) && self.stroke_alpha > 0.0;
        (fill && !self.fill_uncertain) || (stroke && !self.stroke_uncertain)
    }
}

#[derive(Clone, Copy, Default)]
struct TextPosition {
    line: Matrix,
    advance: Option<Advance>,
}

impl TextPosition {
    fn set_line(&mut self, line: Matrix) {
        self.line = line;
        self.advance = Some(Advance::default());
    }
}

enum Event {
    Line {
        newline: bool,
    },
    Run {
        text: String,
        origin: (f64, f64),
        font_size: f64,
        bounds: Rect,
        quad: [(f64, f64); 4],
        suppressed: bool,
    },
}

struct Interpreter<'a> {
    pdf: &'a Document,
    layers: &'a Layers,
    events: Vec<Event>,
    encodings: HashMap<*const Dictionary, Encoding<'a>>,
    metrics: HashMap<*const Dictionary, Option<Metrics<'a>>>,
    forms: Vec<ObjectId>,
    source_remaining: usize,
    operations_remaining: usize,
    paint_checks: usize,
    text_written: usize,
    text_limit: usize,
    has_nontext: bool,
    has_hidden: bool,
    visual_mode: VisualInferenceMode,
    paths: Vec<PdfPath>,
    include_hidden: bool,
    included_hidden: bool,
}

impl<'a> Interpreter<'a> {
    fn read_stream(&mut self, stream: &Stream) -> Result<Vec<u8>, Error> {
        if stream.dict.has(b"F") {
            return Err(unsupported("External PDF content streams are unsupported."));
        }
        let bytes = if stream.dict.has(b"Filter") {
            stream
                .decompressed_content_with_limit(self.source_remaining)
                .map_err(invalid)?
        } else {
            if stream.content.len() > self.source_remaining {
                return Err(unsupported("PDF content exceeds the per-page limit."));
            }
            stream.content.clone()
        };
        self.source_remaining -= bytes.len();
        Ok(bytes)
    }

    fn walk(
        &mut self,
        bytes: &[u8],
        resources: Option<&'a Dictionary>,
        mut state: Graphics<'a>,
    ) -> Result<(), Error> {
        let operations = Content::decode_strict(bytes).map_err(invalid)?.operations;
        self.operations_remaining = self
            .operations_remaining
            .checked_sub(operations.len())
            .ok_or_else(|| unsupported("The PDF page has too many graphics operations."))?;
        let mut saved = Vec::new();
        let mut marked = Vec::new();
        let mut path = Path::default();
        let mut pending_clip = false;
        let mut position = TextPosition::default();
        let mut inside_text = false;
        for operation in &operations {
            let args = &operation.operands;
            let operator = operation.operator.as_str();
            let visible = marked.last().copied().unwrap_or(true);
            match operator {
                "BMC" | "BDC" => {
                    if marked.len() >= MAX_NESTING {
                        return Err(unsupported("PDF marked content is nested too deeply."));
                    }
                    let local = if operator == "BDC" {
                        self.layers.marked(self.pdf, resources, args)?
                    } else {
                        let [tag] = args.as_slice() else {
                            return Err(malformed("Invalid PDF marked content."));
                        };
                        if tag.as_name().map_err(invalid)? == b"OC" {
                            return Err(malformed(
                                "PDF optional content is missing its visibility property.",
                            ));
                        }
                        true
                    };
                    marked.push(visible && local);
                }
                "EMC" => {
                    marked
                        .pop()
                        .ok_or_else(|| malformed("Unbalanced PDF marked content."))?;
                }
                "q" => {
                    if saved.len() >= MAX_NESTING {
                        return Err(unsupported("PDF graphics states are nested too deeply."));
                    }
                    saved.push((state, inside_text.then_some(position)));
                }
                "Q" => {
                    let (restored, saved_text) = saved
                        .pop()
                        .ok_or_else(|| malformed("Unbalanced PDF graphics state."))?;
                    if saved_text.is_some() != inside_text {
                        return Err(malformed(
                            "A PDF graphics-state pair crosses a text object.",
                        ));
                    }
                    state = restored;
                    if let Some(saved_text) = saved_text {
                        position = saved_text;
                    }
                    self.line(false);
                }
                "cm" => {
                    state.transform = state.transform.then(Matrix(numbers(args)?));
                    self.line(false);
                }
                "gs" => apply_ext_state(
                    self.pdf,
                    resource(self.pdf, resources, b"ExtGState", args)?
                        .as_dict()
                        .map_err(invalid)?,
                    &mut state,
                )?,
                "w" => state.line_width = positive_number(args)?,
                "M" => state.miter_limit = positive_number(args)?.max(1.0),
                "J" => state.line_cap = line_style(args)?,
                "j" => state.line_join = line_style(args)?,
                "cs" | "CS" => {
                    let [color_space] = args.as_slice() else {
                        return Err(malformed("Invalid PDF color space selector."));
                    };
                    let uncertain = !solid_color_space(self.pdf, resources, color_space);
                    if operator == "cs" {
                        state.fill_uncertain = uncertain;
                    } else {
                        state.stroke_uncertain = uncertain;
                    }
                }
                "scn" if matches!(args.last(), Some(Object::Name(_))) => {
                    state.fill_uncertain = true
                }
                "SCN" if matches!(args.last(), Some(Object::Name(_))) => {
                    state.stroke_uncertain = true
                }
                "g" | "rg" | "k" => state.fill_uncertain = false,
                "G" | "RG" | "K" => state.stroke_uncertain = false,
                "BT" if !inside_text => {
                    inside_text = true;
                    position.set_line(Matrix::IDENTITY);
                    self.line(false);
                }
                "ET" if inside_text => {
                    inside_text = false;
                    self.line(true);
                }
                "BT" | "ET" => return Err(malformed("Unbalanced PDF text object.")),
                "Tm" => {
                    position.set_line(Matrix(numbers(args)?));
                    self.line(false);
                }
                "TL" => state.leading = numbers::<1>(args)?[0],
                "Ts" => state.rise = numbers::<1>(args)?[0],
                "Tz" => state.horizontal = numbers::<1>(args)?[0] / 100.0,
                "Tc" => state.character = numbers::<1>(args)?[0],
                "Tw" => state.word = numbers::<1>(args)?[0],
                "Tr" => {
                    let [Object::Integer(mode @ 0..=3)] = args.as_slice() else {
                        return Err(unsupported("PDF text clipping modes are unsupported."));
                    };
                    state.text_mode = *mode;
                }
                "Td" | "TD" => {
                    let [x, y] = numbers(args)?;
                    if operator == "TD" {
                        state.leading = -y;
                    }
                    position.set_line(position.line.shift(x, y));
                    self.line(y != 0.0);
                }
                "T*" => {
                    position.set_line(position.line.shift(0.0, -state.leading));
                    self.line(true);
                }
                "Tf" => {
                    let [font, size] = args.as_slice() else {
                        return Err(malformed("Invalid PDF font selector."));
                    };
                    state.font = Some(
                        resource(self.pdf, resources, b"Font", std::slice::from_ref(font))?
                            .as_dict()
                            .map_err(invalid)?,
                    );
                    state.font_size = numbers::<1>(std::slice::from_ref(size))?[0];
                }
                "Tj" | "'" | "\"" | "TJ" if inside_text => {
                    let parts = match (operator, args.as_slice()) {
                        ("TJ", [Object::Array(parts)]) => parts.as_slice(),
                        ("Tj" | "'", [string @ Object::String(_, _)]) => {
                            std::slice::from_ref(string)
                        }
                        ("\"", [word, character, string @ Object::String(_, _)]) => {
                            state.word = numbers::<1>(std::slice::from_ref(word))?[0];
                            state.character = numbers::<1>(std::slice::from_ref(character))?[0];
                            std::slice::from_ref(string)
                        }
                        _ => return Err(malformed("Invalid PDF text operand.")),
                    };
                    if matches!(operator, "'" | "\"") {
                        position.set_line(position.line.shift(0.0, -state.leading));
                        self.line(true);
                    }
                    self.show(parts, &mut position, state, visible)?;
                }
                "Tj" | "'" | "\"" | "TJ" => {
                    return Err(malformed("PDF text show outside a text object."))
                }
                "re" => path.rectangle(args, state.transform)?,
                "m" => path.move_to(args, state.transform)?,
                "l" => path.line_to(args, state.transform)?,
                "h" => path.close(),
                "c" => path.points::<6>(args, state.transform)?,
                "v" | "y" => path.points::<4>(args, state.transform)?,
                "W" | "W*" => pending_clip = true,
                "n" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                    if (visible || self.include_hidden) && operator != "n" {
                        self.paint_path(&path, state, operator)?;
                    }
                    if pending_clip {
                        let rectangle = if matches!(path, Path::Empty) {
                            Rect([0.0; 4])
                        } else {
                            path.exact_rectangle().ok_or_else(|| {
                                unsupported("A nonrectangular PDF clip is unsupported.")
                            })?
                        };
                        state.intersect_clip(rectangle);
                    }
                    path = Path::Empty;
                    pending_clip = false;
                }
                "Do" if visible || self.include_hidden => {
                    self.paint_object(resources, state, args, visible)?
                }
                "BI" => {
                    let [Object::Stream(image)] = args.as_slice() else {
                        return Err(unsupported(
                            "An inline PDF image could not be decoded safely.",
                        ));
                    };
                    if visible {
                        self.paint_image(&image.dict, resources, state)?;
                    }
                }
                "ID" | "EI" => return Err(malformed("Unexpected PDF inline image data.")),
                "sh" if visible => {
                    self.has_nontext = true;
                    if state.fill_alpha == 1.0 {
                        self.audit_paint(state.clip, false)?;
                    }
                }
                _ => {}
            }
        }
        if !saved.is_empty() || !marked.is_empty() || inside_text || pending_clip {
            return Err(malformed("An unbalanced PDF content scope was found."));
        }
        Ok(())
    }

    fn show(
        &mut self,
        parts: &[Object],
        position: &mut TextPosition,
        state: Graphics<'a>,
        visible: bool,
    ) -> Result<(), Error> {
        let font = state
            .font
            .ok_or_else(|| malformed("PDF text has no selected font."))?;
        let key = std::ptr::from_ref(font);
        let transform = state.transform.then(position.line);
        let start = position.advance.unwrap_or_default();
        let (x, y) = transform.apply(start.0, state.rise);
        if !x.is_finite() || !y.is_finite() {
            return Err(malformed("Invalid PDF text position."));
        }
        let geometry = self
            .metrics
            .entry(key)
            .or_insert_with(|| Metrics::new(self.pdf, font));
        let measured = match (geometry, position.advance) {
            (Some(metrics), Some(advance)) => text_geometry::measure(
                metrics,
                Spacing {
                    size: state.font_size,
                    horizontal: state.horizontal,
                    word: state.word,
                    character: state.character,
                },
                advance,
                parts,
                state.rise,
            )?,
            _ => None,
        };
        position.advance = measured.map(|(advance, _)| advance);
        if !parts
            .iter()
            .any(|part| matches!(part, Object::String(bytes, _) if !bytes.is_empty()))
        {
            return Ok(());
        }
        if measured.is_some_and(|(_, bounds)| bounds.is_none()) {
            // A run consisting solely of verified empty space glyphs has no ink.
            return Ok(());
        }
        let initially_hidden =
            !visible || !state.paints_text() || state.clip.is_empty() || !transform.has_area();
        if initially_hidden && !self.include_hidden {
            self.has_hidden = true;
            return Ok(());
        }
        if !state.has_solid_text_paint() && !self.include_hidden {
            return Err(unsupported(
                "PDF text painted with an unverified color space is unsupported.",
            ));
        }
        let source_bounds = if self.include_hidden {
            measured
                .and_then(|(_, bounds)| bounds)
                .unwrap_or(Rect([start.0, state.rise, start.0, state.rise]))
        } else {
            measured.and_then(|(_, bounds)| bounds).ok_or_else(|| {
                unsupported("PDF text bounds cannot be verified for the selected font.")
            })?
        };
        let mut bounds = source_bounds.mapped(transform)?;
        let mut quad = source_bounds.corners().map(|(x, y)| transform.apply(x, y));
        if matches!(state.text_mode, 1 | 2) && state.stroke_alpha > 0.0 {
            let margin =
                0.5 * state.line_width * state.miter_limit * state.transform.length_bound();
            bounds = bounds.expanded(margin);
            quad = bounds.corners();
        }
        let outside = bounds.intersection(state.clip).is_empty();
        if outside && !self.include_hidden {
            self.has_hidden = true;
            return Ok(());
        }
        if !state.clip.contains(bounds) && !self.include_hidden {
            return Err(unsupported(
                "A PDF text run crosses an active clipping boundary.",
            ));
        }
        let encoding = match self.encodings.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                font.get_font_encoding_with_limit(self.pdf, MAX_PAGE_BYTES)
                    .map_err(invalid)?,
            ),
        };
        let mut text = String::new();
        let budget = self.text_limit.saturating_sub(self.text_written);
        for part in parts {
            match part {
                Object::String(bytes, _) => encoding
                    .write_to_string(bytes, &mut text)
                    .map_err(invalid)?,
                Object::Integer(adjustment) if *adjustment < -100 => space(&mut text),
                Object::Real(adjustment) if *adjustment < -100.0 => space(&mut text),
                Object::Integer(_) | Object::Real(_) => (),
                _ => return Err(malformed("Invalid PDF text array element.")),
            }
            check_budget(&text, budget)?;
        }
        self.text_written += text.len();
        self.included_hidden |= self.include_hidden
            && !text.trim().is_empty()
            && (initially_hidden || outside || !state.clip.contains(bounds));
        self.events.push(Event::Run {
            text,
            bounds,
            quad,
            origin: (x, y),
            font_size: state.font_size.abs(),
            suppressed: false,
        });
        Ok(())
    }

    fn paint_path(
        &mut self,
        path: &Path,
        state: Graphics<'_>,
        operator: &str,
    ) -> Result<(), Error> {
        let Some(bounds) = path.bounds() else {
            return Ok(());
        };
        let fill = !matches!(operator, "S" | "s") && state.fill_alpha > 0.0;
        let stroke = !matches!(operator, "f" | "F" | "f*") && state.stroke_alpha > 0.0;
        let closed_operator = matches!(operator, "s" | "b" | "b*");
        let polygon = path
            .polygon()
            .map(|(vertices, count, closed)| (vertices, count, closed || closed_operator));
        if (fill || stroke)
            && self.visual_mode != VisualInferenceMode::NativeOnly
            && self.paths.len() <= 500
            && state.clip.contains(bounds)
        {
            self.paths.push(
                polygon.map_or(PdfPath::Partial, |(vertices, count, closed)| {
                    PdfPath::Polyline {
                        vertices,
                        count,
                        closed,
                        fill,
                        stroke,
                    }
                }),
            );
        }
        if fill {
            self.has_nontext = true;
            if state.fill_alpha == 1.0 {
                self.audit_geometry(
                    bounds.intersection(state.clip),
                    path.exact_rectangle().is_some() && !state.fill_uncertain,
                    |quad| {
                        polygon.is_none_or(|(vertices, count, _)| {
                            convex_overlap(&vertices[..count], quad, 0.0)
                        })
                    },
                )?;
            }
        }
        if stroke {
            self.has_nontext = true;
            if state.stroke_alpha == 1.0 {
                let max_scale = state.transform.largest_scale();
                let radius = 0.5 * state.line_width * max_scale;
                let margin = radius * state.miter_limit.max(2.0_f64.sqrt());
                self.audit_geometry(
                    bounds.expanded(margin).intersection(state.clip),
                    false,
                    |quad| {
                        polygon.is_none_or(|(vertices, count, closed)| {
                            polygon_stroke_overlap(&vertices[..count], closed, state, radius, quad)
                        })
                    },
                )?;
            }
        }
        Ok(())
    }

    fn paint_object(
        &mut self,
        resources: Option<&'a Dictionary>,
        mut state: Graphics<'a>,
        args: &[Object],
        visible: bool,
    ) -> Result<(), Error> {
        let table = resource_dict(self.pdf, resources, b"XObject")?;
        let raw = table.get(one_name(args)?).map_err(invalid)?;
        let (id, object) = self.pdf.dereference(raw).map_err(invalid)?;
        let stream = object.as_stream().map_err(invalid)?;
        let dict = &stream.dict;
        let mut visible = visible;
        if let Ok(layer) = dict.get(b"OC") {
            visible &= self.layers.visible(self.pdf, layer)?;
            if !visible && !self.include_hidden {
                self.has_hidden = true;
                return Ok(());
            }
        }
        match name(dict, b"Subtype") {
            Some(b"Form") => {
                if dict.has(b"Group") || dict.has(b"Ref") {
                    return Err(unsupported(
                        "PDF transparency groups and reference forms are unsupported.",
                    ));
                }
                let id = id.ok_or_else(|| malformed("A PDF form must be an indirect stream."))?;
                if self.forms.len() >= MAX_NESTING || self.forms.contains(&id) {
                    return Err(unsupported("A PDF form is recursive or nested too deeply."));
                }
                if dict.has(b"Matrix") {
                    let matrix = dict
                        .get_deref(b"Matrix", self.pdf)
                        .map_err(invalid)?
                        .as_array()
                        .map_err(invalid)?;
                    state.transform = state.transform.then(Matrix(numbers(matrix)?));
                }
                if !state.transform.axis_aligned() {
                    return Err(unsupported(
                        "A PDF form has a non-axis-aligned bounding clip.",
                    ));
                }
                let form_clip = dict
                    .get_deref(b"BBox", self.pdf)
                    .map_err(invalid)?
                    .as_array()
                    .map_err(invalid)?;
                state.intersect_clip(Rect::from_array(form_clip)?.mapped(state.transform)?);
                let nested = if dict.has(b"Resources") {
                    Some(dictionary(self.pdf, dict, b"Resources")?)
                } else {
                    resources
                };
                let bytes = self.read_stream(stream)?;
                self.forms.push(id);
                self.line(false);
                let hidden_before = self.events.len();
                let result = self.walk(&bytes, nested, state);
                if self.include_hidden && !visible {
                    self.included_hidden |= self.events[hidden_before..].iter().any(
                        |event| matches!(event, Event::Run { text, .. } if !text.trim().is_empty()),
                    );
                }
                self.forms.pop();
                self.line(false);
                result
            }
            Some(b"Image") => self.paint_image(dict, resources, state),
            _ => Err(unsupported("An unsupported PDF drawing object was found.")),
        }
    }

    fn paint_image(
        &mut self,
        dict: &Dictionary,
        resources: Option<&Dictionary>,
        state: Graphics<'_>,
    ) -> Result<(), Error> {
        self.has_nontext = true;
        if state.fill_alpha == 1.0 {
            let bounds = Rect([0.0, 0.0, 1.0, 1.0])
                .mapped(state.transform)?
                .intersection(state.clip);
            let solid = dict
                .get(b"ColorSpace")
                .or_else(|_| dict.get(b"CS"))
                .is_ok_and(|space| solid_color_space(self.pdf, resources, space));
            let opaque = solid
                && !dict.has(b"F")
                && !dict.has(b"SMask")
                && !dict.has(b"Mask")
                && !dict.has(b"Alternates")
                && !dict.has(b"SMaskInData")
                && !dict.has(b"ImageMask")
                && !dict.has(b"IM")
                && state.transform.axis_aligned();
            self.audit_paint(bounds, opaque)?;
        }
        Ok(())
    }

    fn audit_paint(&mut self, bounds: Rect, opaque: bool) -> Result<(), Error> {
        self.audit_geometry(bounds, opaque, |_| true)
    }

    fn audit_geometry(
        &mut self,
        bounds: Rect,
        opaque: bool,
        overlaps: impl Fn(&[(f64, f64); 4]) -> bool,
    ) -> Result<(), Error> {
        if bounds.is_empty() {
            return Ok(());
        }
        for event in &mut self.events {
            self.paint_checks = self
                .paint_checks
                .checked_sub(1)
                .ok_or_else(|| unsupported("PDF paint visibility checking exceeds its limit."))?;
            let Event::Run {
                bounds: prior,
                quad,
                suppressed,
                ..
            } = event
            else {
                continue;
            };
            if *suppressed {
                continue;
            }
            let prior = *prior;
            if bounds.intersection(prior).is_empty() || !overlaps(quad) {
                continue;
            }
            if self.include_hidden {
                self.included_hidden = true;
            } else if opaque && bounds.contains(prior) {
                *suppressed = true;
                self.has_hidden = true;
            } else {
                return Err(unsupported(
                    "A PDF drawing may obscure only part of a text run.",
                ));
            }
        }
        Ok(())
    }

    fn line(&mut self, newline: bool) {
        self.events.push(Event::Line { newline });
    }

    fn finish(self, mut positions: Option<&mut Recorder>) -> Result<PageContent, Error> {
        let mut output = String::new();
        let mut labels = Vec::new();
        for event in self.events {
            match event {
                Event::Line {
                    newline: line_break,
                } => {
                    if let Some(positions) = positions.as_deref_mut() {
                        positions.start_line();
                    }
                    if line_break {
                        newline(&mut output);
                    }
                }
                Event::Run {
                    text,
                    origin,
                    font_size,
                    bounds,
                    suppressed: false,
                    ..
                } => {
                    let start = output.len();
                    output.push_str(&text);
                    if !self.paths.is_empty() && labels.len() <= 500 && !text.trim().is_empty() {
                        labels.push(PdfText {
                            text,
                            origin,
                            bounds: bounds.0,
                        });
                    }
                    if let Some(positions) = positions.as_deref_mut() {
                        positions.record(start..output.len(), origin, Some(font_size))?;
                    }
                }
                Event::Run {
                    suppressed: true, ..
                } => {}
            }
            check_budget(&output, self.text_limit)?;
        }
        let drawing = pdf_table(&self.paths, &labels)
            .map(Block::Table)
            .or_else(|| pdf_diagram(&self.paths, &labels, self.visual_mode));
        if output.trim().is_empty() && drawing.is_none() && (self.has_nontext || self.has_hidden) {
            return Err(unsupported(
                "A PDF page has content but no verifiably visible text.",
            ));
        }
        Ok(PageContent {
            text: output,
            drawing,
            included_hidden: self.included_hidden,
        })
    }
}

fn unsupported(message: &'static str) -> Error {
    Error::Unsupported(message)
}

fn line_style(operands: &[Object]) -> Result<u8, Error> {
    let [Object::Integer(style @ 0..=2)] = operands else {
        return Err(malformed("Invalid PDF line cap or join."));
    };
    Ok(*style as u8)
}

fn convex_overlap(polygon: &[(f64, f64)], quad: &[(f64, f64); 4], margin: f64) -> bool {
    let interval = |points: &[(f64, f64)], axis: (f64, f64)| {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for &(x, y) in points {
            let coordinate = x * axis.0 + y * axis.1;
            min = min.min(coordinate);
            max = max.max(coordinate);
        }
        (min, max)
    };
    for points in [polygon, quad.as_slice()] {
        for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
            let axis = (a.1 - b.1, b.0 - a.0);
            let length = axis.0.hypot(axis.1);
            if length == 0.0 {
                continue;
            }
            let (lo, hi) = interval(polygon, axis);
            let (text_lo, text_hi) = interval(quad, axis);
            let expanded = margin * length;
            if hi + expanded <= text_lo || text_hi <= lo - expanded {
                return false;
            }
        }
    }
    true
}

fn polygon_stroke_overlap(
    vertices: &[(f64, f64)],
    closed: bool,
    state: Graphics<'_>,
    radius: f64,
    quad: &[(f64, f64); 4],
) -> bool {
    if vertices.len() < 2 {
        return true;
    }
    let mut factor = if !closed && state.line_cap == 2 {
        2.0_f64.sqrt()
    } else {
        1.0
    };
    if state.line_join == 0 && vertices.len() >= 3 {
        if state.transform.is_similarity() {
            let start = if closed { 0 } else { 1 };
            let end = if closed {
                vertices.len()
            } else {
                vertices.len() - 1
            };
            for index in start..end {
                let prev = vertices[(index + vertices.len() - 1) % vertices.len()];
                let point = vertices[index];
                let next = vertices[(index + 1) % vertices.len()];
                let left = (prev.0 - point.0, prev.1 - point.1);
                let right = (next.0 - point.0, next.1 - point.1);
                let lm = left.0.hypot(left.1);
                let rm = right.0.hypot(right.1);
                if lm != 0.0 && rm != 0.0 {
                    let dot = ((left.0 * right.0 + left.1 * right.1) / (lm * rm)).clamp(-1.0, 1.0);
                    let miter = (2.0 / (1.0 - dot)).sqrt();
                    factor = factor.max(miter.min(state.miter_limit));
                }
            }
        } else {
            factor = factor.max(state.miter_limit);
        }
    }
    let margin = radius * factor;
    if vertices
        .windows(2)
        .any(|segment| convex_overlap(segment, quad, margin))
    {
        return true;
    }
    closed && convex_overlap(&[vertices[vertices.len() - 1], vertices[0]], quad, margin)
}

fn one_name(operands: &[Object]) -> Result<&[u8], Error> {
    let [operand] = operands else {
        return Err(malformed("Invalid PDF resource selector."));
    };
    operand.as_name().map_err(invalid)
}

fn positive_number(operands: &[Object]) -> Result<f64, Error> {
    let [value] = numbers(operands)?;
    if value < 0.0 {
        return Err(malformed("Invalid negative PDF graphics setting."));
    }
    Ok(value)
}

fn resource_dict<'a>(
    pdf: &'a Document,
    resources: Option<&'a Dictionary>,
    kind: &[u8],
) -> Result<&'a Dictionary, Error> {
    dictionary(
        pdf,
        resources.ok_or_else(|| malformed("PDF resources are missing."))?,
        kind,
    )
}

fn resource<'a>(
    pdf: &'a Document,
    resources: Option<&'a Dictionary>,
    kind: &[u8],
    args: &[Object],
) -> Result<&'a Object, Error> {
    resource_dict(pdf, resources, kind)?
        .get_deref(one_name(args)?, pdf)
        .map_err(invalid)
}

fn apply_ext_state(
    pdf: &Document,
    settings: &Dictionary,
    state: &mut Graphics<'_>,
) -> Result<(), Error> {
    for (key, object) in settings.iter() {
        let object = pdf.dereference(object).map_err(invalid)?.1;
        match key.as_slice() {
            b"ca" | b"CA" => {
                let [alpha] = numbers(std::slice::from_ref(object))?;
                if !(0.0..=1.0).contains(&alpha) {
                    return Err(malformed("Invalid PDF opacity."));
                }
                if key == b"ca" {
                    state.fill_alpha = alpha;
                } else {
                    state.stroke_alpha = alpha;
                }
            }
            b"LW" => state.line_width = positive_number(std::slice::from_ref(object))?,
            b"ML" => state.miter_limit = positive_number(std::slice::from_ref(object))?.max(1.0),
            b"LC" => state.line_cap = line_style(std::slice::from_ref(object))?,
            b"LJ" => state.line_join = line_style(std::slice::from_ref(object))?,
            b"Type" | b"D" | b"RI" | b"FL" | b"SA" => (),
            b"BM"
                if object
                    .as_name()
                    .is_ok_and(|mode| matches!(mode, b"Normal" | b"Compatible")) =>
            {
                ()
            }
            b"SMask" if object.as_name().ok() == Some(b"None") => (),
            b"AIS" if matches!(object, Object::Boolean(false)) => (),
            _ => {
                return Err(unsupported(
                    "A PDF blend, mask or extended graphics setting is unsupported.",
                ))
            }
        }
    }
    Ok(())
}

fn solid_color_space(pdf: &Document, resources: Option<&Dictionary>, color_space: &Object) -> bool {
    let Ok((_, space)) = pdf.dereference(color_space) else {
        return false;
    };
    let space = if let Ok(key) = space.as_name() {
        if matches!(
            key,
            b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"G" | b"RGB" | b"CMYK"
        ) {
            return true;
        }
        let Some(resolved) = resources
            .and_then(|resources| dictionary(pdf, resources, b"ColorSpace").ok())
            .and_then(|table| table.get_deref(key, pdf).ok())
        else {
            return false;
        };
        resolved
    } else {
        space
    };
    let name = match space {
        Object::Name(name) => name.as_slice(),
        Object::Array(values) => {
            if let Some(Ok(name)) = values.first().map(Object::as_name) {
                name
            } else {
                return false;
            }
        }
        _ => return false,
    };
    matches!(
        name,
        b"DeviceGray"
            | b"DeviceRGB"
            | b"DeviceCMYK"
            | b"CalGray"
            | b"CalRGB"
            | b"Lab"
            | b"ICCBased"
    )
}

fn page_geometry(pdf: &Document, mut page: ObjectId) -> Result<(Rect, Option<&Dictionary>), Error> {
    let (mut bounds, mut crop, mut resources) = (None, None, None);
    for _ in 0..64 {
        let node = pdf.get_dictionary(page).map_err(invalid)?;
        for (key, slot) in [
            (b"MediaBox".as_slice(), &mut bounds),
            (b"CropBox".as_slice(), &mut crop),
        ] {
            if slot.is_none() && node.has(key) {
                let value = node
                    .get_deref(key, pdf)
                    .map_err(invalid)?
                    .as_array()
                    .map_err(invalid)?;
                let rectangle = Rect::from_array(value)?;
                if rectangle.is_empty() {
                    return Err(malformed("Invalid PDF page box."));
                }
                *slot = Some(rectangle);
            }
        }
        if resources.is_none() && node.has(b"Resources") {
            resources = Some(dictionary(pdf, node, b"Resources")?);
        }
        if !node.has(b"Parent") {
            let bounds =
                bounds.ok_or_else(|| malformed("No PDF page bounds could be resolved."))?;
            return Ok((bounds.intersection(crop.unwrap_or(bounds)), resources));
        }
        page = node
            .get(b"Parent")
            .map_err(invalid)?
            .as_reference()
            .map_err(invalid)?;
    }
    Err(malformed("PDF page inheritance is nested too deeply."))
}
