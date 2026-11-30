use super::{invalid, malformed, name, numbers, Matrix};
use crate::Error;
use lopdf::{content::Content, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};

const MAX_GROUPS: usize = 4096;
const MAX_RASTER_LAYER_OBJECTS: usize = 1_000_000;
const MAX_RASTER_LAYER_STREAM_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct Layers {
    groups: HashMap<ObjectId, bool>,
}

/// The rasterizer implements a static view configuration. Check dynamic
/// visibility before giving it the original content streams.
pub(crate) fn validate_raster_visibility(pdf: &Document) -> Result<(), Error> {
    let layers = Layers::load(pdf)?;
    let mut object_budget = MAX_RASTER_LAYER_OBJECTS;
    for object in pdf.objects.values() {
        check_visibility_object(pdf, &layers, object, &mut object_budget)?;
    }
    if !pdf.catalog().map_err(invalid)?.has(b"OCProperties") {
        return Ok(());
    }
    let mut stream_budget = MAX_RASTER_LAYER_STREAM_BYTES;
    let mut streams = HashSet::new();
    for page in pdf.get_pages().into_values() {
        streams.extend(pdf.get_page_contents(page));
    }
    for (&id, object) in &pdf.objects {
        if let Object::Stream(stream) = object {
            if name(&stream.dict, b"Subtype") == Some(b"Form") {
                streams.insert(id);
            }
        }
    }
    for id in streams {
        let stream = pdf
            .get_object(id)
            .map_err(invalid)?
            .as_stream()
            .map_err(invalid)?;
        check_visibility_stream(pdf, &layers, stream, &mut stream_budget, &mut object_budget)?;
    }
    Ok(())
}

fn check_visibility_stream(
    pdf: &Document,
    layers: &Layers,
    stream: &Stream,
    byte_budget: &mut usize,
    object_budget: &mut usize,
) -> Result<(), Error> {
    if stream.dict.has(b"F") {
        return Err(unsupported_layer());
    }
    let decoded;
    let bytes = if stream.dict.has(b"Filter") {
        decoded = stream
            .decompressed_content_with_limit(*byte_budget)
            .map_err(invalid)?;
        &decoded
    } else {
        &stream.content
    };
    *byte_budget = byte_budget
        .checked_sub(bytes.len())
        .ok_or_else(unsupported_layer)?;
    let content = Content::decode_strict(bytes).map_err(invalid)?;
    for operation in content.operations {
        match (operation.operator.as_str(), operation.operands.as_slice()) {
            ("BI", []) => return Err(unsupported_layer()),
            ("BDC", [Object::Name(tag), property]) if tag == b"OC" => {
                if !matches!(property, Object::Name(_)) {
                    layers.visible(pdf, property)?;
                    check_visibility_object(pdf, layers, property, object_budget)?;
                }
            }
            ("BDC" | "BMC", [Object::Name(tag), ..]) if tag == b"OC" => {
                return Err(unsupported_layer());
            }
            _ => (),
        }
    }
    Ok(())
}

fn check_visibility_object(
    pdf: &Document,
    layers: &Layers,
    object: &Object,
    budget: &mut usize,
) -> Result<(), Error> {
    let mut remaining = vec![object];
    while let Some(object) = remaining.pop() {
        *budget = budget.checked_sub(1).ok_or_else(unsupported_layer)?;
        let dictionary = match object {
            Object::Dictionary(dictionary) => dictionary,
            Object::Stream(stream) => &stream.dict,
            Object::Array(values) => {
                if values.len() > budget.saturating_sub(remaining.len()) {
                    return Err(unsupported_layer());
                }
                remaining.extend(values);
                continue;
            }
            _ => continue,
        };
        let kind = dictionary
            .get_deref(b"Type", pdf)
            .ok()
            .and_then(|ty| ty.as_name().ok());
        if kind == Some(b"OCMD") {
            layers.visible(pdf, object)?;
        } else if dictionary.has(b"VE") || (dictionary.has(b"OCGs") && !dictionary.has(b"D")) {
            return Err(unsupported_layer());
        }
        if let Ok(layer) = dictionary.get(b"OC") {
            layers.visible(pdf, layer)?;
        }
        if dictionary.len() > budget.saturating_sub(remaining.len()) {
            return Err(unsupported_layer());
        }
        remaining.extend(dictionary.iter().map(|(_, value)| value));
    }
    Ok(())
}

impl Layers {
    pub(super) fn load(pdf: &Document) -> Result<Self, Error> {
        let catalog = pdf.catalog().map_err(invalid)?;
        if !catalog.has(b"OCProperties") {
            return Ok(Self {
                groups: HashMap::new(),
            });
        }
        let properties = dictionary(pdf, catalog, b"OCProperties")?;
        let defaults = dictionary(pdf, properties, b"D")?;
        // Usage application can alter the view state based on the viewer,
        // zoom or locale. The static export only resolves default View state.
        if defaults.has(b"AS") {
            let applications = defaults
                .get_deref(b"AS", pdf)
                .map_err(invalid)?
                .as_array()
                .map_err(invalid)?;
            if !applications.is_empty() {
                return Err(unsupported_layer());
            }
        }
        let initial = match defaults.get(b"BaseState") {
            Ok(value) => match pdf
                .dereference(value)
                .map_err(invalid)?
                .1
                .as_name()
                .map_err(invalid)?
            {
                b"ON" => true,
                b"OFF" => false,
                _ => return Err(unsupported_layer()),
            },
            Err(_) => true,
        };
        let entries = properties
            .get_deref(b"OCGs", pdf)
            .map_err(invalid)?
            .as_array()
            .map_err(invalid)?;
        if entries.len() > MAX_GROUPS {
            return Err(unsupported_layer());
        }
        let mut groups = HashMap::with_capacity(entries.len());
        for entry in entries {
            let (id, object) = pdf.dereference(entry).map_err(invalid)?;
            let id = id.ok_or_else(unsupported_layer)?;
            if name(object.as_dict().map_err(invalid)?, b"Type") != Some(b"OCG")
                || groups.insert(id, initial).is_some()
            {
                return Err(unsupported_layer());
            }
        }
        let mut overrides = HashMap::new();
        for (key, value) in [(b"ON".as_slice(), true), (b"OFF".as_slice(), false)] {
            if !defaults.has(key) {
                continue;
            }
            let ids = defaults
                .get_deref(key, pdf)
                .map_err(invalid)?
                .as_array()
                .map_err(invalid)?;
            if ids.len() > MAX_GROUPS {
                return Err(unsupported_layer());
            }
            for id in ids {
                let id = pdf
                    .dereference(id)
                    .map_err(invalid)?
                    .0
                    .ok_or_else(unsupported_layer)?;
                let current = groups.get_mut(&id).ok_or_else(unsupported_layer)?;
                if overrides.insert(id, value).is_some_and(|old| old != value) {
                    return Err(unsupported_layer());
                }
                *current = value;
            }
        }
        Ok(Self { groups })
    }

    pub(super) fn marked(
        &self,
        pdf: &Document,
        resources: Option<&Dictionary>,
        operands: &[Object],
    ) -> Result<bool, Error> {
        let [tag, property] = operands else {
            return Err(malformed("Invalid PDF marked content."));
        };
        if tag.as_name().map_err(invalid)? != b"OC" {
            return Ok(true);
        }
        let object = if let Ok(key) = property.as_name() {
            dictionary(pdf, resources.ok_or_else(unsupported_layer)?, b"Properties")?
                .get(key)
                .map_err(invalid)?
        } else {
            property
        };
        self.visible(pdf, object)
    }

    pub(super) fn visible(&self, pdf: &Document, object: &Object) -> Result<bool, Error> {
        let (id, object) = pdf.dereference(object).map_err(invalid)?;
        let object = object.as_dict().map_err(invalid)?;
        match name(object, b"Type") {
            Some(b"OCG") => self.group(id),
            // OCMD applies one of four rules to a group or group array. A
            // visibility expression can contain more nested dependencies.
            Some(b"OCMD") if !object.has(b"VE") => {
                let raw_groups = object.get(b"OCGs").map_err(invalid)?;
                let groups = match pdf.dereference(raw_groups).map_err(invalid)?.1 {
                    Object::Array(groups) => groups.as_slice(),
                    Object::Dictionary(_) => std::slice::from_ref(raw_groups),
                    _ => return Err(unsupported_layer()),
                };
                if groups.is_empty() || groups.len() > MAX_GROUPS {
                    return Err(unsupported_layer());
                }
                let mut on = 0;
                for group in groups {
                    let id = pdf.dereference(group).map_err(invalid)?.0;
                    if self.group(id)? {
                        on += 1;
                    }
                }
                let policy = if object.has(b"P") {
                    object
                        .get_deref(b"P", pdf)
                        .map_err(invalid)?
                        .as_name()
                        .map_err(invalid)?
                } else {
                    b"AnyOn"
                };
                match policy {
                    b"AllOn" => Ok(on == groups.len()),
                    b"AnyOn" => Ok(on > 0),
                    b"AnyOff" => Ok(on < groups.len()),
                    b"AllOff" => Ok(on == 0),
                    _ => Err(unsupported_layer()),
                }
            }
            _ => Err(unsupported_layer()),
        }
    }

    fn group(&self, id: Option<ObjectId>) -> Result<bool, Error> {
        id.and_then(|id| self.groups.get(&id).copied())
            .ok_or_else(unsupported_layer)
    }
}

fn unsupported_layer() -> Error {
    Error::Unsupported("This PDF optional-content configuration is unsupported.")
}

pub(super) fn dictionary<'a>(
    pdf: &'a Document,
    parent: &'a Dictionary,
    key: &[u8],
) -> Result<&'a Dictionary, Error> {
    parent
        .get_deref(key, pdf)
        .map_err(invalid)?
        .as_dict()
        .map_err(invalid)
}

// PDF clips and transforms live in page user space. Analytic intersections
// below are restricted to axis-aligned rectangles and conservative bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect(pub(super) [f64; 4]);

impl Rect {
    pub(super) fn from_array(array: &[Object]) -> Result<Self, Error> {
        let [x1, y1, x2, y2] = numbers(array)?;
        Ok(Self([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]))
    }

    pub(super) fn is_empty(self) -> bool {
        let [left, bottom, right, top] = self.0;
        left >= right || bottom >= top
    }

    pub(super) fn intersection(self, other: Self) -> Self {
        Self([
            self.0[0].max(other.0[0]),
            self.0[1].max(other.0[1]),
            self.0[2].min(other.0[2]),
            self.0[3].min(other.0[3]),
        ])
    }

    pub(super) fn union(self, other: Self) -> Self {
        Self([
            self.0[0].min(other.0[0]),
            self.0[1].min(other.0[1]),
            self.0[2].max(other.0[2]),
            self.0[3].max(other.0[3]),
        ])
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.0[0] <= other.0[0]
            && self.0[1] <= other.0[1]
            && self.0[2] >= other.0[2]
            && self.0[3] >= other.0[3]
    }

    pub(super) fn expanded(self, margin: f64) -> Self {
        Self([
            self.0[0] - margin,
            self.0[1] - margin,
            self.0[2] + margin,
            self.0[3] + margin,
        ])
    }

    pub(super) fn corners(self) -> [(f64, f64); 4] {
        let [left, bottom, right, top] = self.0;
        [(left, bottom), (right, bottom), (right, top), (left, top)]
    }

    pub(super) fn mapped(self, matrix: Matrix) -> Result<Self, Error> {
        let [x1, y1, x2, y2] = self.0;
        let [p1, p2, p3, p4] = [
            matrix.apply(x1, y1),
            matrix.apply(x2, y1),
            matrix.apply(x1, y2),
            matrix.apply(x2, y2),
        ];
        let bounds = [
            p1.0.min(p2.0).min(p3.0).min(p4.0),
            p1.1.min(p2.1).min(p3.1).min(p4.1),
            p1.0.max(p2.0).max(p3.0).max(p4.0),
            p1.1.max(p2.1).max(p3.1).max(p4.1),
        ];
        if [p1, p2, p3, p4]
            .iter()
            .all(|(x, y)| x.is_finite() && y.is_finite())
        {
            Ok(Self(bounds))
        } else {
            Err(malformed("Invalid transformed PDF bounds."))
        }
    }
}

#[derive(Default)]
pub(super) enum Path {
    #[default]
    Empty,
    Rectangle(Rect),
    Polygon {
        vertices: [(f64, f64); 4],
        count: usize,
        closed: bool,
    },
    Complex(Rect),
}

impl Path {
    pub(super) fn move_to(&mut self, operands: &[Object], matrix: Matrix) -> Result<(), Error> {
        let point = mapped_point(numbers(operands)?, matrix)?;
        if matches!(self, Self::Empty) {
            *self = Self::Polygon {
                vertices: [point; 4],
                count: 1,
                closed: false,
            };
        } else {
            self.extend(point_box(point));
        }
        Ok(())
    }

    pub(super) fn line_to(&mut self, operands: &[Object], matrix: Matrix) -> Result<(), Error> {
        let point = mapped_point(numbers(operands)?, matrix)?;
        match self {
            Self::Empty => return Err(malformed("A PDF path has no current point.")),
            Self::Polygon {
                vertices,
                count,
                closed: false,
            } if *count < vertices.len() => {
                vertices[*count] = point;
                *count += 1;
            }
            Self::Polygon {
                vertices,
                count: 4,
                closed,
            } if point == vertices[0] => {
                *closed = true;
            }
            _ => self.extend(point_box(point)),
        }
        Ok(())
    }

    pub(super) fn close(&mut self) {
        if let Self::Polygon { closed, .. } = self {
            *closed = true;
        }
    }

    pub(super) fn exact_rectangle(&self) -> Option<Rect> {
        match self {
            Self::Rectangle(bounds) => Some(*bounds),
            Self::Polygon {
                vertices, count: 4, ..
            } => {
                let bounds = self.bounds()?;
                if bounds.is_empty() {
                    return Some(bounds);
                }
                let [left, bottom, right, top] = bounds.0;
                let mut corners = 0u8;
                for i in 0..vertices.len() {
                    let (x, y) = vertices[i];
                    let (next_x, next_y) = vertices[(i + 1) % vertices.len()];
                    if (x != left && x != right)
                        || (y != bottom && y != top)
                        || (x != next_x && y != next_y)
                    {
                        return None;
                    }
                    let bit = 1 << (u8::from(x == right) + 2 * u8::from(y == top));
                    if corners & bit != 0 {
                        return None;
                    }
                    corners |= bit;
                }
                Some(bounds)
            }
            _ => None,
        }
    }

    pub(super) fn rectangle(&mut self, operands: &[Object], matrix: Matrix) -> Result<(), Error> {
        let [x, y, w, h] = numbers(operands)?;
        let target =
            Rect([x.min(x + w), y.min(y + h), x.max(x + w), y.max(y + h)]).mapped(matrix)?;
        if matches!(self, Self::Empty) && matrix.axis_aligned() {
            *self = Self::Rectangle(target);
        } else if matches!(self, Self::Empty) {
            let vertices =
                [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(x, y)| matrix.apply(x, y));
            *self = Self::Polygon {
                vertices,
                count: 4,
                closed: true,
            };
        } else {
            self.extend(target);
        }
        Ok(())
    }

    pub(super) fn polygon(&self) -> Option<([(f64, f64); 4], usize, bool)> {
        match self {
            Self::Rectangle(rect) => Some((rect.corners(), 4, true)),
            Self::Polygon {
                vertices,
                count,
                closed,
            } => Some((*vertices, *count, *closed)),
            Self::Empty | Self::Complex(_) => None,
        }
    }

    pub(super) fn points<const N: usize>(
        &mut self,
        operands: &[Object],
        matrix: Matrix,
    ) -> Result<(), Error> {
        for point in numbers::<N>(operands)?.chunks_exact(2) {
            let (x, y) = matrix.apply(point[0], point[1]);
            if !x.is_finite() || !y.is_finite() {
                return Err(malformed("Invalid transformed PDF path."));
            }
            self.extend(Rect([x, y, x, y]));
        }
        Ok(())
    }

    fn extend(&mut self, bounds: Rect) {
        *self = Self::Complex(match self.bounds() {
            Some(prior) => prior.union(bounds),
            None => bounds,
        });
    }

    pub(super) fn bounds(&self) -> Option<Rect> {
        match self {
            Self::Empty => None,
            Self::Rectangle(bounds) | Self::Complex(bounds) => Some(*bounds),
            Self::Polygon {
                vertices, count, ..
            } => vertices[..*count]
                .iter()
                .copied()
                .map(point_box)
                .reduce(Rect::union),
        }
    }
}

fn mapped_point([x, y]: [f64; 2], matrix: Matrix) -> Result<(f64, f64), Error> {
    let (x, y) = matrix.apply(x, y);
    if x.is_finite() && y.is_finite() {
        Ok((x, y))
    } else {
        Err(malformed("Invalid transformed PDF path."))
    }
}

fn point_box((x, y): (f64, f64)) -> Rect {
    Rect([x, y, x, y])
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn layered_fixture() -> Document {
        Document::load_mem(include_bytes!(
            "../../../tests/DocRedock.Tests/Fixtures/Pdf/layer-off.pdf"
        ))
        .unwrap()
    }

    #[test]
    fn raster_layer_preflight_rejects_usage_configurations() {
        let mut pdf = layered_fixture();
        validate_raster_visibility(&pdf).unwrap();
        let defaults = pdf
            .catalog_mut()
            .unwrap()
            .get_mut(b"OCProperties")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .get_mut(b"D")
            .unwrap()
            .as_dict_mut()
            .unwrap();
        defaults.set(
            "AS",
            vec![Object::Dictionary(dictionary! { "Event" => "View" })],
        );
        assert!(matches!(
            validate_raster_visibility(&pdf),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn raster_layer_preflight_rejects_direct_and_referenced_visibility_expressions() {
        let mut pdf = layered_fixture();
        let page = pdf.get_pages()[&1];
        let content = pdf.get_page_contents(page)[0];
        let content = pdf
            .get_object_mut(content)
            .unwrap()
            .as_stream_mut()
            .unwrap();
        let mut bytes = content.content.clone();
        bytes.extend(b"\n/OC << /Type /OCMD /VE [/Not] >> BDC EMC\n");
        content.set_content(bytes);
        assert!(matches!(
            validate_raster_visibility(&pdf),
            Err(Error::Unsupported(_))
        ));

        let mut pdf = layered_fixture();
        pdf.add_object(dictionary! { "Type" => "OCMD", "VE" => vec![Object::from("Not")] });
        assert!(matches!(
            validate_raster_visibility(&pdf),
            Err(Error::Unsupported(_))
        ));
    }
}
