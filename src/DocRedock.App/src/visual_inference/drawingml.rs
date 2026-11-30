use super::sequence::{self, Arrow};
use super::{
    project, Bounds, Connector, Diagram, Drawing, Node, Point, VisualInferenceMode,
    MAX_LABEL_BYTES, MAX_OBJECTS,
};
use crate::{model::BoxError, Block, Format};
use roxmltree::{Document, Node as Xml};
use std::collections::HashMap;

const DRAWING: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
const WORD: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const WORD_FRAME: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
    "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing",
];
const PPTX: &[&str] = &[
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const XLSX: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing",
    "http://purl.oclc.org/ooxml/drawingml/spreadsheetDrawing",
];
const WPS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
const WPG: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingGroup";
const MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
const WORD_OBJECTS: &[&str] = &[DRAWING[0], DRAWING[1], WPS, WPG, PPTX[0], PPTX[1]];

fn matches(node: Xml<'_, '_>, namespaces: &[&str], name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|namespace| namespaces.contains(&namespace))
}

fn child<'a, 'i>(node: Xml<'a, 'i>, namespace: &[&str], name: &str) -> Option<Xml<'a, 'i>> {
    node.children()
        .find(|&child| matches(child, namespace, name))
}

fn object_namespace(format: Format) -> &'static [&'static str] {
    match format {
        Format::Docx => WORD_OBJECTS,
        Format::Pptx => PPTX,
        Format::Xlsx => XLSX,
        Format::Pdf => &[],
    }
}

fn flag(value: Option<&str>) -> bool {
    value.is_some_and(|value| matches!(value.trim(), "1" | "true" | "on"))
}

fn direct_properties<'a, 'i>(object: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    let ns = object.tag_name().namespace()?;
    child(object, &[ns], name).or_else(|| child(object, DRAWING, name))
}

fn identity<'a, 'i>(object: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    direct_properties(object, "cNvPr").or_else(|| {
        ["nvSpPr", "nvCxnSpPr", "nvGrpSpPr"]
            .into_iter()
            .find_map(|name| direct_properties(object, name))
            .and_then(|node| direct_properties(node, "cNvPr"))
    })
}

pub(crate) fn alternate_visible(node: Xml<'_, '_>) -> bool {
    for branch in node.ancestors() {
        let Some(alternate) = branch
            .parent()
            .filter(|&n| matches(n, &[MC], "AlternateContent"))
        else {
            if matches(branch, &[MC], "Choice") || matches(branch, &[MC], "Fallback") {
                return false;
            }
            continue;
        };
        if selected_alternate_branch(alternate) != Some(branch) {
            return false;
        }
    }
    true
}

pub(crate) fn selected_alternate_branch<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    if !matches(node, &[MC], "AlternateContent") {
        return None;
    }
    node.children()
        .find(|&choice| {
            matches(choice, &[MC], "Choice")
                && choice.attribute("Requires").is_some_and(|value| {
                    !value.trim().is_empty()
                        && value.split_whitespace().all(|prefix| {
                            choice
                                .lookup_namespace_uri(Some(prefix))
                                .is_some_and(|uri| {
                                    [DRAWING, WORD, PPTX, XLSX, &[WPS, WPG]]
                                        .iter()
                                        .any(|namespaces| namespaces.contains(&uri))
                                })
                        })
                })
        })
        .or_else(|| child(node, &[MC], "Fallback"))
}

fn encloses_shape(node: Xml<'_, '_>, format: Format) -> bool {
    ["sp", "cxnSp", "wsp"]
        .into_iter()
        .any(|kind| matches(node, object_namespace(format), kind))
}

fn word_visibility(node: Xml<'_, '_>, include_hidden: bool, allow_deleted: bool) -> bool {
    for ancestor in node.ancestors().filter(Xml::is_element) {
        let name = ancestor.tag_name().name();
        if !allow_deleted
            && ["del", "moveFrom"]
                .into_iter()
                .any(|tag| matches(ancestor, WORD, tag))
        {
            return false;
        }
        if !include_hidden
            && name == "r"
            && matches(ancestor, WORD, "r")
            && child(ancestor, WORD, "rPr").is_some_and(|run| {
                ["vanish", "specVanish", "webHidden"]
                    .into_iter()
                    .any(|name| {
                        child(run, WORD, name).is_some_and(|element| {
                            WORD.iter()
                                .find_map(|ns| element.attribute((*ns, "val")))
                                .is_none_or(|value| flag(Some(value)))
                        })
                    })
            })
        {
            return false;
        }
    }
    true
}

pub(crate) fn object_hidden(object: Xml<'_, '_>, format: Format) -> bool {
    object.ancestors().filter(Xml::is_element).any(|node| {
        if format == Format::Docx
            && (matches(node, WORD_FRAME, "anchor") || matches(node, WORD_FRAME, "inline"))
        {
            child(node, WORD_FRAME, "docPr")
                .is_some_and(|properties| flag(properties.attribute("hidden")))
        } else {
            node.tag_name()
                .namespace()
                .is_some_and(|ns| object_namespace(format).contains(&ns))
                && identity(node).is_some_and(|properties| flag(properties.attribute("hidden")))
        }
    })
}

#[derive(Clone, Copy)]
struct Transform([f64; 6]);

impl Transform {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn translate(x: f64, y: f64) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, x, y])
    }

    fn scale(x: f64, y: f64) -> Self {
        Self([x, 0.0, 0.0, y, 0.0, 0.0])
    }

    fn apply(self, point: Point) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point::new(a * point.x + c * point.y + e, b * point.x + d * point.y + f)
    }

    fn compose(self, next: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [p, q, r, s, t, u] = next.0;
        let origin = Self([a, b, c, d, e, f]).apply(Point::new(t, u));
        Self([
            a * p + c * q,
            b * p + d * q,
            a * r + c * s,
            b * r + d * s,
            origin.x,
            origin.y,
        ])
    }
}

#[derive(Clone, Copy)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Frame {
    fn local(frame: Xml<'_, '_>) -> Option<Self> {
        let off = child(frame, DRAWING, "off")?;
        let ext = child(frame, DRAWING, "ext")?;
        Some(Self {
            x: coordinate(off, "x")?,
            y: coordinate(off, "y")?,
            width: coordinate(ext, "cx")?,
            height: coordinate(ext, "cy")?,
        })
    }

    fn transform(self, xml: Option<Xml<'_, '_>>) -> Transform {
        let (sine, cosine) = xml
            .and_then(|n| coordinate(n, "rot"))
            .map_or((0.0, 1.0), |angle| {
                (angle / 60_000.0).to_radians().sin_cos()
            });
        let flip_x = if xml.is_some_and(|n| flag(n.attribute("flipH"))) {
            -1.0
        } else {
            1.0
        };
        let flip_y = if xml.is_some_and(|n| flag(n.attribute("flipV"))) {
            -1.0
        } else {
            1.0
        };
        let x = self.width * 0.5;
        let y = self.height * 0.5;
        Transform::translate(self.x + x, self.y + y)
            .compose(Transform([cosine, sine, -sine, cosine, 0.0, 0.0]))
            .compose(Transform::scale(flip_x, flip_y))
            .compose(Transform::translate(-x, -y))
    }
}

fn coordinate(node: Xml<'_, '_>, attr: &str) -> Option<f64> {
    let value: i64 = node.attribute(attr)?.trim().parse().ok()?;
    (value.unsigned_abs() <= 1_000_000_000_000).then_some(value as f64)
}

fn groups<'a, 'i>(object: Xml<'a, 'i>, format: Format) -> impl Iterator<Item = Xml<'a, 'i>> {
    object.ancestors().skip(1).filter(move |&node| {
        matches(node, object_namespace(format), "grpSp") || matches(node, &[WPG], "wgp")
    })
}

fn group_transform(frame: Frame, xml: Option<Xml<'_, '_>>) -> Transform {
    let offset = xml.and_then(|element| child(element, DRAWING, "chOff"));
    let extent = xml.and_then(|element| child(element, DRAWING, "chExt"));
    let x = offset
        .and_then(|node| coordinate(node, "x"))
        .unwrap_or_default();
    let y = offset
        .and_then(|node| coordinate(node, "y"))
        .unwrap_or_default();
    let scaled = extent
        .and_then(|node| Some((coordinate(node, "cx")?, coordinate(node, "cy")?)))
        .filter(|&(w, h)| w > 0.0 && h > 0.0)
        .map_or(Transform::IDENTITY, |(w, h)| {
            Transform::scale(frame.width / w, frame.height / h)
        });
    frame
        .transform(xml)
        .compose(scaled)
        .compose(Transform::translate(-x, -y))
}

fn shape_label<'a, 'i>(
    object: Xml<'a, 'i>,
    format: Format,
    visible: &impl Fn(Xml<'a, 'i>) -> bool,
) -> String {
    let mut text = String::new();
    let mut previous_paragraph = None;
    for item in object.descendants().filter(|&node| {
        (matches(node, DRAWING, "t") || matches(node, WORD, "t") || matches(node, WORD, "delText"))
            && node
                .ancestors()
                .skip(1)
                .find(|&ancestor| encloses_shape(ancestor, format))
                == Some(object)
            && visible(node)
    }) {
        let Some(piece) = item.text().filter(|piece| !piece.is_empty()) else {
            continue;
        };
        let paragraph = item
            .ancestors()
            .skip(1)
            .take_while(|ancestor| *ancestor != object)
            .find(|&ancestor| matches(ancestor, DRAWING, "p") || matches(ancestor, WORD, "p"))
            .map(|node| node.id());
        let separator = !text.is_empty()
            && paragraph != previous_paragraph
            && !text.ends_with(char::is_whitespace)
            && !piece.starts_with(char::is_whitespace);
        if text
            .len()
            .saturating_add(piece.len() + usize::from(separator))
            > MAX_LABEL_BYTES
        {
            // An overlong label cannot safely identify an inferred attachment.
            return String::new();
        }
        if separator {
            text.push(' ');
        }
        text.push_str(piece);
        previous_paragraph = paragraph;
    }
    text.trim().to_owned()
}

fn native_alias<'a, 'i>(object: Xml<'a, 'i>, name: &str) -> Option<&'a str> {
    child(object, DRAWING, name)
        .or_else(|| direct_properties(object, "cNvCxnSpPr").and_then(|n| child(n, DRAWING, name)))
        .or_else(|| {
            direct_properties(object, "nvCxnSpPr")
                .and_then(|n| direct_properties(n, "cNvCxnSpPr"))
                .and_then(|n| child(n, DRAWING, name))
        })
        .and_then(|node| node.attribute("id"))
}

fn arrow(preset: &str) -> Option<((f64, f64), (f64, f64), bool, bool)> {
    match preset {
        "rightArrow" => Some(((0.0, 0.5), (1.0, 0.5), false, true)),
        "leftArrow" => Some(((0.0, 0.5), (1.0, 0.5), true, false)),
        "upArrow" => Some(((0.5, 0.0), (0.5, 1.0), true, false)),
        "downArrow" => Some(((0.5, 0.0), (0.5, 1.0), false, true)),
        "leftRightArrow" => Some(((0.0, 0.5), (1.0, 0.5), true, true)),
        "upDownArrow" => Some(((0.5, 0.0), (0.5, 1.0), true, true)),
        _ => None,
    }
}

fn connector_route(
    properties: Option<Xml<'_, '_>>,
    preset: &str,
    ends: [(f64, f64); 2],
    place: impl Fn(f64, f64) -> Point,
) -> Vec<Point> {
    let adjust = |name| {
        properties
            .and_then(|node| child(node, DRAWING, "prstGeom"))
            .and_then(|node| child(node, DRAWING, "avLst"))
            .and_then(|guides| {
                guides.children().find(|&node| {
                    matches(node, DRAWING, "gd")
                        && node
                            .attribute("name")
                            .is_some_and(|key| key == name || name == "adj1" && key == "adj")
                })
            })
            .and_then(|node| node.attribute("fmla"))
            .and_then(|value| value.strip_prefix("val "))
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && value.abs() <= 1_000_000.0)
            .map_or(0.5, |value| value / 100_000.0)
    };
    let unit = match preset {
        "bentConnector2" => vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)],
        "bentConnector3" => {
            let x = adjust("adj1");
            vec![(0.0, 0.0), (x, 0.0), (x, 1.0), (1.0, 1.0)]
        }
        "bentConnector4" => {
            let (x, y) = (adjust("adj1"), adjust("adj2"));
            vec![(0.0, 0.0), (x, 0.0), (x, y), (1.0, y), (1.0, 1.0)]
        }
        "bentConnector5" => {
            let (x1, x2, y) = (adjust("adj1"), adjust("adj3"), adjust("adj2"));
            vec![
                (0.0, 0.0),
                (x1, 0.0),
                (x1, y),
                (x2, y),
                (x2, 1.0),
                (1.0, 1.0),
            ]
        }
        _ => ends.to_vec(),
    };
    unit.into_iter().map(|(x, y)| place(x, y)).collect()
}

fn port_objects<'a, 'i>(
    root: Xml<'a, 'i>,
    format: Format,
    mode: VisualInferenceMode,
    include_hidden: bool,
    frames: &HashMap<roxmltree::NodeId, Frame>,
    visible: impl Fn(Xml<'a, 'i>) -> bool,
) -> Option<Block> {
    let mut drawing = Drawing::default();
    let mut sequence_shapes = Vec::new();
    let mut sequence_lines = Vec::new();
    let examine_sequence = mode != VisualInferenceMode::NativeOnly;
    let mut examined = 0;
    let visible = |node| visible(node) && alternate_visible(node);
    for object in root
        .descendants()
        .filter(|&node| encloses_shape(node, format))
    {
        examined += 1;
        if examined > MAX_OBJECTS {
            return Some(Diagram::diagnostic_only("VisualInferenceResourceLimit"));
        }
        if !visible(object) || (!include_hidden && object_hidden(object, format)) {
            continue;
        }
        if format == Format::Docx && !object.ancestors().any(|n| matches(n, WORD, "drawing")) {
            continue;
        }
        let properties = direct_properties(object, "spPr");
        let transform = properties.and_then(|properties| child(properties, DRAWING, "xfrm"));
        let native_source = native_alias(object, "stCxn");
        let native_target = native_alias(object, "endCxn");
        let source = native_source.map(str::to_owned);
        let target = native_target.map(str::to_owned);
        let line = properties.and_then(|properties| child(properties, DRAWING, "ln"));
        let arrow_kind = |name| {
            let Some(end) = line.and_then(|n| child(n, DRAWING, name)) else {
                return Arrow::None;
            };
            match end.attribute("type") {
                None | Some("none") => Arrow::None,
                Some("arrow" | "open") => Arrow::Open,
                Some(_) => Arrow::Filled,
            }
        };
        let local = frames
            .get(&object.id())
            .copied()
            .or_else(|| transform.and_then(Frame::local));
        let Some(local) = local.filter(|frame| frame.width >= 0.0 && frame.height >= 0.0) else {
            if source.is_some() && target.is_some() {
                // An explicit connection does not depend on geometry of its own.
                let origin = Point::new(0.0, 0.0);
                drawing.connectors.push(Connector {
                    start: origin,
                    end: origin,
                    source,
                    target,
                    head: arrow_kind("headEnd") != Arrow::None,
                    tail: arrow_kind("tailEnd") != Arrow::None,
                    label: shape_label(object, format, &visible),
                });
            }
            continue;
        };
        let group_nodes: Vec<_> = groups(object, format).take(33).collect();
        if group_nodes.len() > 32 {
            drawing.partial = true;
            continue;
        }
        let mut matrix = Transform::IDENTITY;
        for group in group_nodes.into_iter().rev() {
            let transform =
                direct_properties(group, "grpSpPr").and_then(|node| child(node, DRAWING, "xfrm"));
            if let Some(frame) = frames
                .get(&group.id())
                .copied()
                .or_else(|| transform.and_then(Frame::local))
            {
                matrix = matrix.compose(group_transform(frame, transform));
            }
        }
        matrix = matrix.compose(local.transform(transform));
        let shape_point = |x, y| matrix.apply(Point::new(local.width * x, local.height * y));
        let Some(bounds) = Bounds::of(&[
            shape_point(0.0, 0.0),
            shape_point(1.0, 0.0),
            shape_point(1.0, 1.0),
            shape_point(0.0, 1.0),
        ]) else {
            drawing.partial = true;
            continue;
        };
        let preset = properties
            .and_then(|properties| child(properties, DRAWING, "prstGeom"))
            .and_then(|node| node.attribute("prst"))
            .unwrap_or("");
        let label = shape_label(object, format, &visible);
        let id = identity(object)
            .and_then(|node| node.attribute("id"))
            .map(str::to_owned);
        let directional_shape = if format == Format::Xlsx {
            arrow(preset)
        } else {
            None
        };
        if object.tag_name().name() == "cxnSp"
            || matches!(preset, "line" | "lineInv" | "straightConnector1")
            || source.is_some()
            || target.is_some()
            || directional_shape.is_some()
            || preset.starts_with("bentConnector")
            || preset.starts_with("curvedConnector")
        {
            let ((sx, sy), (ex, ey), inferred_head, inferred_tail) = directional_shape
                .unwrap_or_else(|| {
                    if preset == "lineInv" {
                        ((0.0, 1.0), (1.0, 0.0), false, false)
                    } else {
                        ((0.0, 0.0), (1.0, 1.0), false, false)
                    }
                });
            let head = if inferred_head {
                Arrow::Filled
            } else {
                arrow_kind("headEnd")
            };
            let tail = if inferred_tail {
                Arrow::Filled
            } else {
                arrow_kind("tailEnd")
            };
            if examine_sequence {
                sequence_lines.push(sequence::Line {
                    id,
                    route: connector_route(properties, preset, [(sx, sy), (ex, ey)], shape_point),
                    dashed: line.is_some_and(|line| {
                        child(line, DRAWING, "custDash").is_some()
                            || child(line, DRAWING, "prstDash")
                                .and_then(|n| n.attribute("val"))
                                .is_some_and(|name| name != "solid")
                    }),
                    head,
                    tail,
                    label: label.clone(),
                    native_endpoints: native_source.zip(native_target),
                });
            }
            drawing.connectors.push(Connector {
                start: shape_point(sx, sy),
                end: shape_point(ex, ey),
                source,
                target,
                head: head != Arrow::None,
                tail: tail != Arrow::None,
                label,
            });
        } else if matches!(preset, "triangle" | "rtTriangle") && label.is_empty() {
            drawing.detached_heads.push(bounds);
        } else if bounds.width() > 0.0 && bounds.height() > 0.0 {
            let label_only = direct_properties(object, "cNvSpPr")
                .is_some_and(|n| flag(n.attribute("txBox")))
                || direct_properties(object, "nvSpPr")
                    .and_then(|n| direct_properties(n, "cNvSpPr"))
                    .is_some_and(|n| flag(n.attribute("txBox")))
                || object
                    .descendants()
                    .any(|n| matches(n, WORD, "txbxContent"))
                || matches!(format, Format::Xlsx | Format::Pptx)
                    && preset == "rect"
                    && bounds.width() > bounds.height() * 1.6;
            if examine_sequence {
                sequence_shapes.push(sequence::Shape {
                    id: id.clone(),
                    bounds,
                    text: label.clone(),
                    text_box: label_only
                        || properties.is_some_and(|n| child(n, DRAWING, "noFill").is_some()),
                });
            }
            if !label.is_empty() {
                drawing.nodes.push(Node {
                    id,
                    bounds,
                    text: label,
                    label_only,
                    rounded: preset == "roundRect",
                });
            }
        }
    }
    // Connections without a transform still have native meaning, but cannot
    // contribute a route to the sequence recognizer.
    if examine_sequence && sequence_lines.len() == drawing.connectors.len() {
        if let Some(sequence) =
            sequence::recognize(&sequence_shapes, &sequence_lines, format == Format::Xlsx)
        {
            return Some(Block::Diagram(Diagram {
                mermaid: sequence.body,
                diagnostic: (sequence.unresolved || drawing.partial)
                    .then_some("VisualConnectorUnresolved"),
                consumed_shape_ids: sequence.consumed_text,
            }));
        }
    }
    // A smaller rectangular text object beside a shaft is a candidate label.
    // Other rectangles remain endpoint candidates even when very wide.
    let largest = drawing
        .nodes
        .iter()
        .map(|node| node.bounds.minor_axis())
        .fold(0.0, f64::max);
    for node in &mut drawing.nodes {
        if node.label_only && node.bounds.minor_axis() > largest * 0.58 {
            node.label_only = false;
        }
    }
    project(drawing, format, mode)
}

pub(crate) fn drawingml<'a, 'i>(
    root: Xml<'a, 'i>,
    format: Format,
    mode: VisualInferenceMode,
    include_hidden: bool,
    allow_deleted: bool,
) -> Option<Block> {
    drawingml_when(root, format, mode, include_hidden, allow_deleted, |_| true)
}

pub(crate) fn drawingml_when<'a, 'i>(
    root: Xml<'a, 'i>,
    format: Format,
    mode: VisualInferenceMode,
    include_hidden: bool,
    allow_deleted: bool,
    visible: impl Fn(Xml<'a, 'i>) -> bool,
) -> Option<Block> {
    port_objects(
        root,
        format,
        mode,
        include_hidden,
        &HashMap::new(),
        |node| {
            visible(node)
                && (format != Format::Docx || word_visibility(node, include_hidden, allow_deleted))
        },
    )
}

pub(crate) fn worksheet_drawing(
    sheet_xml: &str,
    drawing_xml: &str,
    mode: VisualInferenceMode,
    include_hidden: bool,
) -> Result<Option<Block>, BoxError> {
    if sheet_xml.len() > 16 * 1024 * 1024 || drawing_xml.len() > 16 * 1024 * 1024 {
        return Ok(Some(Diagram::diagnostic_only(
            "VisualInferenceResourceLimit",
        )));
    }
    let sheet = Document::parse(sheet_xml)?;
    let drawing = Document::parse(drawing_xml)?;
    let root = drawing.root_element();
    if !matches(root, XLSX, "wsDr") {
        return Err("The drawing part is not a worksheet DrawingML part.".into());
    }
    let frames =
        crate::sheet_drawing::inference_anchors(sheet.root_element(), root, include_hidden)?
            .into_iter()
            .map(|(id, [x, y, width, height])| {
                (
                    id,
                    Frame {
                        x: x as f64,
                        y: y as f64,
                        width: width as f64,
                        height: height as f64,
                    },
                )
            })
            .collect();
    Ok(port_objects(
        root,
        Format::Xlsx,
        mode,
        include_hidden,
        &frames,
        |node| node.ancestors().any(|n| frames.contains_key(&n.id())),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_sequence_canvas_keeps_independent_explicit_edges() {
        let transform = |x, y, w, h| {
            format!(r#"<a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{w}" cy="{h}"/></a:xfrm>"#)
        };
        let shape = |id, title, x| {
            let placement = transform(x, 10, 80, 30);
            format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}"/></p:nvSpPr>
                <p:spPr>{placement}</p:spPr>
                <p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp>"#
            )
        };
        let connector = |placement: &str, arrow: bool, endpoints, label| {
            let arrow = if arrow {
                r#"<a:ln><a:tailEnd type="triangle"/></a:ln>"#
            } else {
                ""
            };
            format!(
                r#"<p:cxnSp><p:nvCxnSpPr><p:cNvCxnSpPr>{endpoints}</p:cNvCxnSpPr></p:nvCxnSpPr>
                <p:spPr>{placement}{arrow}</p:spPr>
                <p:txBody><a:p><a:r><a:t>{label}</a:t></a:r></a:p></p:txBody></p:cxnSp>"#
            )
        };
        let mut sequence = shape(2, "Client", 20);
        sequence.push_str(&shape(3, "Server", 140));
        for x in [60, 180] {
            sequence.push_str(&connector(&transform(x, 40, 0, 360), false, "", ""));
        }
        for (index, label) in ["begin", "check", "finish"].into_iter().enumerate() {
            let endpoints = if index == 0 {
                r#"<a:stCxn id="2"/><a:endCxn id="3"/>"#
            } else {
                ""
            };
            sequence.push_str(&connector(
                &transform(60, 70 + 40 * index as i32, 120, 0),
                true,
                endpoints,
                label,
            ));
        }
        let recognize = |contents: &str, mode| {
            let xml = format!(
                r#"<p:spTree xmlns:p="{}" xmlns:a="{}">{contents}</p:spTree>"#,
                PPTX[0], DRAWING[0],
            );
            let document = Document::parse(&xml).unwrap();
            let Some(Block::Diagram(diagram)) =
                drawingml(document.root_element(), Format::Pptx, mode, false, false)
            else {
                panic!("expected diagram");
            };
            diagram.mermaid
        };
        for mode in [VisualInferenceMode::Safe, VisualInferenceMode::Balanced] {
            let original = recognize(sequence.as_str(), mode);
            assert!(original.contains("sequenceDiagram"), "{original}");
            assert!(original.contains("P1->>P2: begin"), "{original}");

            // A mixed connector has no transform, or has coordinates that look
            // like a message but native aliases pointing to independent shapes.
            for placement in [String::new(), transform(60, 200, 120, 0)] {
                let mut mixed = sequence.clone();
                mixed.push_str(&shape(4, "Review", 340));
                mixed.push_str(&shape(5, "Decision", 540));
                mixed.push_str(&connector(
                    &placement,
                    true,
                    r#"<a:stCxn id="4"/><a:endCxn id="5"/>"#,
                    "reviewed",
                ));
                let diagram = recognize(mixed.as_str(), mode);
                assert!(diagram.contains("flowchart"), "{diagram}");
                assert!(diagram.contains("n2 -->|reviewed| n3"), "{diagram}");
            }
        }
    }
}
