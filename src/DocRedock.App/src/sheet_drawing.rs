//! Worksheet anchors mapped onto the visible cell grid before DrawingML rendering.

mod axes;
#[cfg(test)]
mod tests;

use std::fmt::Write;

use roxmltree::{Document, Node, ParsingOptions};

use self::axes::{Grid, MAX_COLUMNS, MAX_ROWS};
use crate::{
    layout::{render_slide_layout_with_assets, Asset, AssetRequest, LayoutParts},
    model::BoxError,
};

const EMU_PER_PIXEL: i64 = 9_525;
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_COORDINATE: i64 = 2_000_000_000;
const MAX_EDGE_PX: u32 = 32_768;
const MAX_OBJECTS: usize = 8192;
const MAX_XML_DEPTH: usize = 64;

const XDR: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing",
    "http://purl.oclc.org/ooxml/drawingml/spreadsheetDrawing",
];
const DRAWING: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
const CHART: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/chart",
    "http://purl.oclc.org/ooxml/drawingml/chart",
];
const REL: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
const MC: &[&str] = &["http://schemas.openxmlformats.org/markup-compatibility/2006"];
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const DIAGRAM: &[&str] = crate::layout::DIAGRAM_NS;

type Xml<'a, 'i> = Node<'a, 'i>;

#[derive(Default)]
pub(crate) struct SheetDrawing {
    pub(crate) svg: String,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) warnings: Vec<String>,
}

pub(crate) fn render_sheet_drawing(
    sheet_xml: &str,
    drawing_xml: &str,
    theme_xml: Option<&str>,
    asset: impl FnMut(AssetRequest<'_>) -> Result<Option<Asset>, BoxError>,
) -> Result<SheetDrawing, BoxError> {
    let drawing = parse_xml(drawing_xml)?;
    let root = drawing.root_element();
    if !is_element(root, XDR, "wsDr") {
        return Err("The drawing part is not a worksheet DrawingML part.".into());
    }
    let sheet = parse_xml(sheet_xml)?;
    let grid = Grid::from_worksheet(sheet.root_element())?;
    let mut result = SheetDrawing::default();
    let mut tree = String::new();
    write!(
        tree,
        r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="{}" xmlns:r="{}" xmlns:c="{}" xmlns:dgm="{}" xmlns:am3d="{}" xmlns:a3danim="{}"><p:cSld><p:bg><p:bgPr><a:noFill/></p:bgPr></p:bg><p:spTree>"#,
        DRAWING[0],
        REL[0],
        CHART[0],
        DIAGRAM[0],
        crate::layout::MODEL3D_NS,
        crate::layout::MODEL3D_ANIMATION_NS,
    )?;

    let mut omitted = 0;
    let mut count = 0;
    for anchor in drawing_children(root, &mut omitted)? {
        if !in_namespace(anchor, XDR)
            || !matches!(
                anchor.tag_name().name(),
                "twoCellAnchor" | "oneCellAnchor" | "absoluteAnchor"
            )
        {
            omitted += 1;
            continue;
        }
        let anchored_frame = Frame::from_anchor(anchor, &grid, true);
        for object in drawing_children(anchor, &mut omitted)? {
            if ["from", "to", "pos", "ext", "clientData"]
                .iter()
                .any(|name| is_element(object, XDR, name))
            {
                continue;
            }
            let Some(kind) = ObjectKind::of(object) else {
                omitted += 1;
                continue;
            };
            if kind.hidden(object) {
                continue;
            }
            let Some(mut frame) = anchored_frame else {
                omitted += 1;
                continue;
            };
            if (frame.width == 0 || frame.height == 0) && !kind.is_line(object) {
                continue;
            }
            let transform = kind.transform(object);
            frame = frame.unrotate_anchor(transform);
            let Some((right, bottom)) = frame.viewport(transform, kind.stroke_padding(object))
            else {
                omitted += 1;
                continue;
            };
            count += 1;
            if count > MAX_OBJECTS {
                return Err("The Excel drawing part exceeds 8192 visible anchors.".into());
            }
            result.width_px = result.width_px.max(right);
            result.height_px = result.height_px.max(bottom);
            write_object(&mut tree, object, kind, frame, transform, &mut omitted)?;
        }
    }
    if omitted > 0 {
        result.warnings.push(format!(
            "Excel drawing entries with unsupported content or geometry were omitted ({omitted})."
        ));
    }
    if count == 0 {
        return Ok(result);
    }

    tree.push_str("</p:spTree></p:cSld></p:sld>");
    result.svg = render_slide_layout_with_assets(
        &tree,
        i64::from(result.width_px) * EMU_PER_PIXEL,
        i64::from(result.height_px) * EMU_PER_PIXEL,
        LayoutParts {
            slide_layout: None,
            slide_master: None,
            theme: theme_xml,
            theme_overrides: &[],
        },
        asset,
    )?;
    let unsupported = result
        .svg
        .matches(r#"data-docredock-status="unsupported""#)
        .count();
    if unsupported > 0 {
        result.warnings.push(format!(
            "Excel drawing objects contain features the renderer could not reproduce ({unsupported})."
        ));
    }
    Ok(result)
}

#[derive(Clone, Copy)]
struct Frame {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

impl Frame {
    fn from_anchor(anchor: Xml<'_, '_>, grid: &Grid, visible: bool) -> Option<Self> {
        let name = anchor.tag_name().name();
        let (x, y, width, height) = match name {
            "absoluteAnchor" => {
                let pos = child(anchor, XDR, "pos")?;
                let ext = child(anchor, XDR, "ext")?;
                (
                    coordinate(pos, "x")?,
                    coordinate(pos, "y")?,
                    coordinate(ext, "cx")?,
                    coordinate(ext, "cy")?,
                )
            }
            "oneCellAnchor" => {
                let (x, y) = marker(child(anchor, XDR, "from")?, grid, visible)?;
                let ext = child(anchor, XDR, "ext")?;
                (x, y, coordinate(ext, "cx")?, coordinate(ext, "cy")?)
            }
            "twoCellAnchor" => {
                let from = child(anchor, XDR, "from")?;
                let to = child(anchor, XDR, "to")?;
                let mode = anchor.attribute("editAs").unwrap_or("twoCell");
                if !matches!(mode, "twoCell" | "oneCell" | "absolute") {
                    return None;
                }
                let (x, y) = marker(from, grid, visible && mode != "absolute")?;
                let resize = mode == "twoCell";
                let (left, top) = if resize {
                    (x, y)
                } else {
                    marker(from, grid, false)?
                };
                let (right, bottom) = marker(to, grid, visible && resize)?;
                (x, y, right - left, bottom - top)
            }
            _ => return None,
        };
        (width >= 0 && height >= 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }

    fn unrotate_anchor(self, transform: Option<Xml<'_, '_>>) -> Self {
        let angle = rotation(transform).rem_euclid(21_600_000);
        if !matches!(angle, 2_700_000..8_100_000 | 13_500_000..18_900_000) {
            return self;
        }
        let Some(ext) = transform.and_then(|node| child(node, DRAWING, "ext")) else {
            return self;
        };
        let unrotated = coordinate(ext, "cx").zip(coordinate(ext, "cy"));
        let Some((width, height)) = unrotated else {
            return self;
        };
        let original = width.abs_diff(self.width) + height.abs_diff(self.height);
        let swapped = width.abs_diff(self.height) + height.abs_diff(self.width);
        // Excel can save the axis-aligned visible bounds in the cell anchor and
        // the dimensions before rotation in the DrawingML transform.
        if swapped < original {
            return Self {
                x: self.x + (self.width - self.height) / 2,
                y: self.y + (self.height - self.width) / 2,
                width: self.height,
                height: self.width,
            };
        }
        self
    }

    fn viewport(self, transform: Option<Xml<'_, '_>>, padding: i64) -> Option<(u32, u32)> {
        if [self.x, self.y, self.width, self.height]
            .iter()
            .any(|coordinate| !(-MAX_COORDINATE..=MAX_COORDINATE).contains(coordinate))
        {
            return None;
        }
        let angle = (f64::from(rotation(transform)) / 60_000.0).to_radians();
        let (sine, cosine) = angle.sin_cos();
        let (sine, cosine) = (sine.abs(), cosine.abs());
        let (width, height) = (self.width as f64, self.height as f64);
        let right = self.x as f64 + (width + width * cosine + height * sine) / 2.0;
        let bottom = self.y as f64 + (height + width * sine + height * cosine) / 2.0;
        let edge = |emu: f64| ((emu / EMU_PER_PIXEL as f64).ceil() as i64 + padding).max(1);
        let (right, bottom) = (edge(right), edge(bottom));
        let valid = |value| value <= i64::from(MAX_EDGE_PX);
        (valid(right) && valid(bottom)).then_some((right as u32, bottom as u32))
    }
}

pub(crate) fn inference_anchors(
    sheet: Xml<'_, '_>,
    drawing: Xml<'_, '_>,
    include_hidden: bool,
) -> Result<Vec<(roxmltree::NodeId, [i64; 4])>, BoxError> {
    let grid = Grid::from_worksheet(sheet)?;
    let mut omitted = 0;
    let mut objects = Vec::new();
    let mut pending = vec![(drawing, 0)];
    while let Some((container, depth)) = pending.pop() {
        for anchor in drawing_children(container, &mut omitted)? {
            if is_element(anchor, XDR, "grpSp") && depth < 32 {
                if include_hidden || !ObjectKind::of(anchor).is_some_and(|kind| kind.hidden(anchor))
                {
                    pending.push((anchor, depth + 1));
                }
                continue;
            }
            let frame = match Frame::from_anchor(anchor, &grid, !include_hidden) {
                Some(frame) => frame,
                None => continue,
            };
            for object in drawing_children(anchor, &mut omitted)? {
                let Some(kind) = ObjectKind::of(object) else {
                    continue;
                };
                if !include_hidden && kind.hidden(object) {
                    continue;
                }
                let frame = frame.unrotate_anchor(kind.transform(object));
                objects.push((object.id(), [frame.x, frame.y, frame.width, frame.height]));
            }
        }
    }
    Ok(objects)
}

/// Geometry of a worksheet print area in the visible drawing coordinate system.
pub(crate) fn worksheet_print_rect(
    worksheet: Xml<'_, '_>,
    area: crate::sheet_layout::SheetArea,
) -> Result<SheetPrintRect, BoxError> {
    let grid = Grid::from_worksheet(worksheet)?;
    let (left, top) = grid.position(area.first_column, area.first_row, 0, 0, true);
    let (right, bottom) = grid.position(area.last_column + 1, area.last_row + 1, 0, 0, true);
    Ok(SheetPrintRect {
        left,
        top,
        right,
        bottom,
    })
}

pub(crate) struct SheetPrintRect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl SheetPrintRect {
    pub(crate) fn intersects(&self, [x, y, width, height]: [i64; 4]) -> bool {
        self.left < self.right
            && self.top < self.bottom
            && x < self.right
            && y < self.bottom
            && x.saturating_add(width.max(1)) > self.left
            && y.saturating_add(height.max(1)) > self.top
    }

    pub(crate) fn pixel_origin(&self) -> (u64, u64) {
        (
            (self.left / EMU_PER_PIXEL) as u64,
            (self.top / EMU_PER_PIXEL) as u64,
        )
    }
}

fn marker(node: Xml<'_, '_>, grid: &Grid, visible: bool) -> Option<(i64, i64)> {
    let col = child(node, XDR, "col")?
        .text()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let row = child(node, XDR, "row")?
        .text()?
        .trim()
        .parse::<u32>()
        .ok()?;
    if col >= MAX_COLUMNS || row >= MAX_ROWS {
        return None;
    }
    let offset = |name| {
        let value = child(node, XDR, name)?.text()?.trim().parse::<i64>().ok()?;
        (-MAX_COORDINATE..=MAX_COORDINATE)
            .contains(&value)
            .then_some(value)
    };
    Some(grid.position(col, row, offset("colOff")?, offset("rowOff")?, visible))
}

fn coordinate(node: Xml<'_, '_>, name: &str) -> Option<i64> {
    let value = node.attribute(name)?.trim().parse::<i64>().ok()?;
    (-MAX_COORDINATE..=MAX_COORDINATE)
        .contains(&value)
        .then_some(value)
}

fn rotation(transform: Option<Xml<'_, '_>>) -> i32 {
    transform
        .and_then(|node| node.attribute("rot"))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

#[derive(Clone, Copy)]
struct ObjectKind {
    name: &'static str,
    properties: Option<&'static str>,
    metadata: &'static str,
}

impl ObjectKind {
    fn of(node: Xml<'_, '_>) -> Option<Self> {
        if !in_namespace(node, XDR) {
            return None;
        }
        let (name, properties, metadata) = match node.tag_name().name() {
            "sp" => ("sp", Some("spPr"), "nvSpPr"),
            "cxnSp" => ("cxnSp", Some("spPr"), "nvCxnSpPr"),
            "pic" => ("pic", Some("spPr"), "nvPicPr"),
            "grpSp" => ("grpSp", Some("grpSpPr"), "nvGrpSpPr"),
            "graphicFrame" => ("graphicFrame", None, "nvGraphicFramePr"),
            _ => return None,
        };
        Some(Self {
            name,
            properties,
            metadata,
        })
    }

    fn hidden(self, node: Xml<'_, '_>) -> bool {
        child(node, XDR, self.metadata)
            .and_then(|node| child(node, XDR, "cNvPr"))
            .is_some_and(|node| is_on(node.attribute("hidden")))
    }

    fn is_line(self, object: Xml<'_, '_>) -> bool {
        self.name == "cxnSp"
            || self
                .properties
                .and_then(|name| child(object, XDR, name))
                .and_then(|properties| child(properties, DRAWING, "prstGeom"))
                .and_then(|preset| preset.attribute("prst"))
                .is_some_and(|geometry| {
                    matches!(
                        geometry,
                        "line" | "straightConnector1" | "bentConnector2" | "bentConnector3"
                    )
                })
    }

    fn stroke_padding(self, object: Xml<'_, '_>) -> i64 {
        // Allow for marker heads and antialiasing outside the anchor box.
        let width = self
            .properties
            .and_then(|name| child(object, XDR, name))
            .and_then(|properties| child(properties, DRAWING, "ln"))
            .and_then(|line| coordinate(line, "w"))
            .unwrap_or(0);
        ((4 * width + EMU_PER_PIXEL - 1) / EMU_PER_PIXEL).max(4)
    }

    fn transform<'a, 'i>(self, object: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
        match self.properties {
            Some(name) => child(child(object, XDR, name)?, DRAWING, "xfrm"),
            None => child(object, XDR, "xfrm"),
        }
    }
}

fn write_object(
    out: &mut String,
    object: Xml<'_, '_>,
    kind: ObjectKind,
    frame: Frame,
    transform: Option<Xml<'_, '_>>,
    omitted: &mut usize,
) -> Result<(), BoxError> {
    let name = kind.name;
    write!(out, "<p:{name}>")?;
    for node in object.children().filter(|node| node.is_element()) {
        if !is_element(node, XDR, kind.properties.unwrap_or("xfrm")) {
            copy_node(out, node, omitted, 0)?;
        }
    }
    let prefix = if kind.properties.is_some() { "a" } else { "p" };
    if let Some(name) = kind.properties {
        write!(out, "<p:{name}>")?;
    }
    write!(out, "<{prefix}:xfrm")?;
    if let Some(transform) = transform {
        for name in ["rot", "flipH", "flipV"] {
            if let Some(value) = transform.attribute(name) {
                write!(out, " {name}=\"")?;
                escape_xml(out, value);
                out.push('"');
            }
        }
    }
    let Frame {
        x,
        y,
        width,
        height,
    } = frame;
    write!(
        out,
        r#"><a:off x="{x}" y="{y}"/><a:ext cx="{width}" cy="{height}"/>"#
    )?;
    if let Some(transform) = transform {
        for node in transform.children().filter(|&node| {
            is_element(node, DRAWING, "chOff") || is_element(node, DRAWING, "chExt")
        }) {
            copy_node(out, node, omitted, 0)?;
        }
    }
    write!(out, "</{prefix}:xfrm>")?;
    if let Some(name) = kind.properties {
        if let Some(properties) = child(object, XDR, name) {
            for node in properties
                .children()
                .filter(|&node| !is_element(node, DRAWING, "xfrm"))
            {
                copy_node(out, node, omitted, 0)?;
            }
        }
        write!(out, "</p:{name}>")?;
    }
    write!(out, "</p:{name}>")?;
    Ok(())
}

fn copy_node(
    out: &mut String,
    node: Xml<'_, '_>,
    omitted: &mut usize,
    depth: usize,
) -> Result<(), BoxError> {
    if depth > MAX_XML_DEPTH || out.len() > MAX_XML_BYTES {
        return Err("Excel drawing markup exceeds the nesting or size limit.".into());
    }
    if node.is_text() {
        escape_xml(out, node.text().unwrap_or_default());
    } else if is_element(node, MC, "AlternateContent") {
        if let Some(branch) = compatible_branch(node) {
            for item in branch.children() {
                copy_node(out, item, omitted, depth + 1)?;
            }
        } else {
            *omitted += 1;
        }
    } else if let Some(prefix) = node.tag_name().namespace().and_then(namespace_prefix) {
        let name = node.tag_name().name();
        write!(out, "<{prefix}:{name}")?;
        for attr in node.attributes() {
            let name = attr.name();
            match attr.namespace() {
                None => write!(out, " {name}=\"")?,
                Some(XML) => write!(out, " xml:{name}=\"")?,
                Some(uri) if REL.contains(&uri) => write!(out, " r:{name}=\"")?,
                _ => continue,
            }
            escape_xml(out, attr.value());
            out.push('"');
        }
        out.push('>');
        for item in node.children() {
            copy_node(out, item, omitted, depth + 1)?;
        }
        write!(out, "</{prefix}:{name}>")?;
    }
    Ok(())
}

fn compatible_branch<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    node.children()
        .find(|&branch| {
            is_element(branch, MC, "Choice")
                && branch.attribute("Requires").is_some_and(|requires| {
                    !requires.trim().is_empty()
                        && requires.split_whitespace().all(|prefix| {
                            branch
                                .lookup_namespace_uri(Some(prefix))
                                .and_then(namespace_prefix)
                                .is_some()
                        })
                })
        })
        .or_else(|| child(node, MC, "Fallback"))
}

fn drawing_children<'a, 'i>(
    node: Xml<'a, 'i>,
    omitted: &mut usize,
) -> Result<Vec<Xml<'a, 'i>>, BoxError> {
    fn add<'a, 'i>(
        node: Xml<'a, 'i>,
        output: &mut Vec<Xml<'a, 'i>>,
        omitted: &mut usize,
        depth: usize,
    ) -> Result<(), BoxError> {
        if depth > MAX_XML_DEPTH {
            return Err("Excel drawing compatibility markup exceeds the nesting limit.".into());
        }
        for item in node.children().filter(|node| node.is_element()) {
            if is_element(item, MC, "AlternateContent") {
                if let Some(branch) = compatible_branch(item) {
                    add(branch, output, omitted, depth + 1)?;
                } else {
                    *omitted += 1;
                }
            } else {
                output.push(item);
            }
        }
        Ok(())
    }
    let mut output = Vec::new();
    add(node, &mut output, omitted, 0)?;
    Ok(output)
}

fn namespace_prefix(uri: &str) -> Option<&'static str> {
    if uri == crate::layout::MODEL3D_NS {
        return Some("am3d");
    }
    if uri == crate::layout::MODEL3D_ANIMATION_NS {
        return Some("a3danim");
    }
    [
        (XDR, "p"),
        (DRAWING, "a"),
        (CHART, "c"),
        (DIAGRAM, "dgm"),
        (REL, "r"),
    ]
    .into_iter()
    .find_map(|(namespaces, prefix)| namespaces.contains(&uri).then_some(prefix))
}

fn parse_xml(xml: &str) -> Result<Document<'_>, BoxError> {
    if xml.len() > MAX_XML_BYTES {
        return Err("The Excel drawing or worksheet XML exceeds 16 MiB.".into());
    }
    Ok(Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 750_000,
            entity_resolver: None,
        },
    )?)
}

fn in_namespace(node: Xml<'_, '_>, namespaces: &[&str]) -> bool {
    node.is_element()
        && node
            .tag_name()
            .namespace()
            .is_some_and(|uri| namespaces.contains(&uri))
}

fn is_element(node: Xml<'_, '_>, namespaces: &[&str], name: &str) -> bool {
    in_namespace(node, namespaces) && node.tag_name().name() == name
}

fn child<'a, 'i>(node: Xml<'a, 'i>, namespaces: &[&str], name: &str) -> Option<Xml<'a, 'i>> {
    node.children()
        .find(|&node| is_element(node, namespaces, name))
}

fn is_on(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true"))
}

fn escape_xml(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            _ => out.push(c),
        }
    }
}
