//! Render the saved geometry of a PowerPoint slide to an inert SVG.

mod assets;
pub(crate) mod chart;
mod diagram;
mod model3d;
mod shape_depth;
mod text;
mod theme;
mod word;

use std::fmt::Write;

use roxmltree::{Document, Node, ParsingOptions};

use crate::model::BoxError;
pub(crate) use assets::{Asset, AssetRequest, MAX_PICTURE_BYTES};
pub(crate) use model3d::{
    with_model_playback, ANIMATION_NS as MODEL3D_ANIMATION_NS, MAX_MODEL_BYTES,
    MODEL_NS as MODEL3D_NS,
};
pub(crate) use theme::WordThemeFonts;
use theme::{Color, StyleMatrix, Theme};
pub(crate) use word::{
    legacy_word_picture, legacy_word_textbox, WordShapeRun, CANVAS_NS as WORD_CANVAS_NS,
    SHAPE_NS as WORD_SHAPE_NS,
};

const EMU_PER_PX: f64 = 9_525.0;
const MAX_EMU: i64 = 2_000_000_000;
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_SVG_BYTES: usize = 16 * 1024 * 1024;
const MAX_OBJECTS: usize = 8192;
const MAX_DEPTH: usize = 32;

const PRESENTATION_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const DRAWING_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
pub(crate) const WORD_DRAWING_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
    "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing",
];
const PICTURE_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/picture",
    "http://purl.oclc.org/ooxml/drawingml/picture",
];
pub(crate) const CHART_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/chart",
    "http://purl.oclc.org/ooxml/drawingml/chart",
];
const REL_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
pub(crate) const DIAGRAM_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/diagram",
    "http://purl.oclc.org/ooxml/drawingml/diagram",
];
pub(crate) const DIAGRAM_DRAWING_NS: &str =
    "http://schemas.microsoft.com/office/drawing/2008/diagram";

type Xml<'a, 'input> = Node<'a, 'input>;

pub(crate) enum WordDrawing {
    Rendered {
        svg: String,
        width_emu: u32,
        height_emu: u32,
    },
    Invisible,
    Unsupported,
}

pub(crate) type WordAssetResolver<'a> =
    dyn FnMut(AssetRequest<'_>) -> Result<Option<Asset>, BoxError> + 'a;

pub(crate) fn word_picture_properties<'a, 'input>(
    frame: Xml<'a, 'input>,
) -> Option<Xml<'a, 'input>> {
    let data = drawing(frame, "graphic").and_then(|graphic| drawing(graphic, "graphicData"))?;
    if !data
        .attribute("uri")
        .is_some_and(|uri| PICTURE_NS.contains(&uri))
    {
        return None;
    }
    child(data, PICTURE_NS, "pic")?;
    child(frame, WORD_DRAWING_NS, "docPr")
}

pub(crate) fn render_word_drawing(
    frame: Xml<'_, '_>,
    resolve: &mut WordAssetResolver<'_>,
    runs: &std::collections::HashMap<roxmltree::NodeId, WordShapeRun>,
) -> Result<WordDrawing, BoxError> {
    use WordDrawing::*;
    let Some(document_props) = child(frame, WORD_DRAWING_NS, "docPr") else {
        return Ok(Unsupported);
    };
    if is_on(frame.attribute("hidden")) || is_on(document_props.attribute("hidden")) {
        return Ok(Invisible);
    }
    let Some(extent) = child(frame, WORD_DRAWING_NS, "extent") else {
        return Ok(Unsupported);
    };
    let dimensions = |node: Xml<'_, '_>| -> Option<(u32, u32)> {
        let parse = |name| {
            node.attribute(name)?
                .parse::<u32>()
                .ok()
                .filter(|value| (1..=MAX_EMU as u32).contains(value))
        };
        Some((parse("cx")?, parse("cy")?))
    };
    let Some((width_emu, height_emu)) = dimensions(extent) else {
        return Ok(Unsupported);
    };
    let Some(data) = drawing(frame, "graphic").and_then(|graphic| drawing(graphic, "graphicData"))
    else {
        return Ok(Unsupported);
    };
    if let Some(model) = model3d::reference(data) {
        let width = f64::from(width_emu) / EMU_PER_PX;
        let height = f64::from(height_emu) / EMU_PER_PX;
        let frame = Frame {
            width,
            height,
            matrix: Matrix::IDENTITY,
        };
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.6}" height="{height:.6}" viewBox="0 0 {width:.6} {height:.6}">"#
        );
        if !model3d::render(&mut svg, model, frame, resolve)? {
            return Ok(Unsupported);
        }
        svg.push_str("</svg>");
        return Ok(Rendered {
            svg,
            width_emu,
            height_emu,
        });
    }
    if data
        .attribute("uri")
        .is_some_and(|uri| CHART_NS.contains(&uri))
    {
        let mut references = data
            .children()
            .filter(|&node| is_element(node, CHART_NS, "chart"));
        let Some(id) = references
            .next()
            .and_then(|node| assets::relationship(node, "id"))
        else {
            return Ok(Unsupported);
        };
        if references.next().is_some() {
            return Ok(Unsupported);
        }
        let Some(Asset::Chart(xml)) = resolve(AssetRequest::Chart(id))? else {
            return Ok(Unsupported);
        };
        let width = f64::from(width_emu) / EMU_PER_PX;
        let height = f64::from(height_emu) / EMU_PER_PX;
        let frame = Frame {
            width,
            height,
            matrix: Matrix::IDENTITY,
        };
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.6}" height="{height:.6}" viewBox="0 0 {width:.6} {height:.6}">"#
        );
        if !chart::render(&mut svg, &xml, frame, &Theme::default())? {
            return Ok(Unsupported);
        }
        svg.push_str("</svg>");
        return Ok(Rendered {
            svg,
            width_emu,
            height_emu,
        });
    }
    let mut pictures = |relationship: &str| match resolve(AssetRequest::Picture {
        relationship,
        owner: None,
    })? {
        Some(Asset::Picture(bytes)) => Ok(Some(bytes)),
        _ => Ok(None),
    };
    if let Some(svg) = word::shape_svg(data, width_emu, height_emu, runs, &mut pictures)? {
        return Ok(Rendered {
            svg,
            width_emu,
            height_emu,
        });
    }
    let Some(picture) = data
        .attribute("uri")
        .filter(|uri| PICTURE_NS.contains(uri))
        .and_then(|_| child(data, PICTURE_NS, "pic"))
    else {
        return Ok(Unsupported);
    };
    if child(picture, PICTURE_NS, "nvPicPr")
        .and_then(|props| child(props, PICTURE_NS, "cNvPr"))
        .is_some_and(|props| is_on(props.attribute("hidden")))
    {
        return Ok(Invisible);
    }
    let Some(properties) = child(picture, PICTURE_NS, "spPr") else {
        return Ok(Unsupported);
    };
    if drawing(properties, "custGeom").is_some()
        || drawing_effects(properties).is_some()
        || drawing(properties, "prstGeom")
            .is_some_and(|preset| preset.attribute("prst") != Some("rect"))
        || drawing(properties, "xfrm").is_some_and(|transform| {
            is_on(transform.attribute("flipH"))
                || is_on(transform.attribute("flipV"))
                || !matches!(transform.attribute("rot"), None | Some("0"))
                || drawing(transform, "off").is_some_and(|point| {
                    point.attribute("x") != Some("0") || point.attribute("y") != Some("0")
                })
                || drawing(transform, "ext")
                    .is_some_and(|size| dimensions(size) != Some((width_emu, height_emu)))
        })
    {
        return Ok(Unsupported);
    }
    let Some(fill) = child(picture, PICTURE_NS, "blipFill") else {
        return Ok(Unsupported);
    };
    let Some(id) = drawing(fill, "blip")
        .filter(|blip| assets::relationship(*blip, "link").is_none())
        .and_then(|blip| assets::relationship(blip, "embed"))
    else {
        return Ok(Unsupported);
    };
    match assets::opacity(fill) {
        Some(0.0) => return Ok(Invisible),
        None => return Ok(Unsupported),
        Some(_) => (),
    }
    let Some(bytes) = pictures(id)? else {
        return Ok(Unsupported);
    };
    let (width, height) = (
        f64::from(width_emu) / EMU_PER_PX,
        f64::from(height_emu) / EMU_PER_PX,
    );
    let frame = Frame {
        width,
        height,
        matrix: Matrix::IDENTITY,
    };
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.6}" height="{height:.6}" viewBox="0 0 {width:.6} {height:.6}">"#
    );
    match assets::write_picture(
        &mut svg,
        &bytes,
        fill,
        frame,
        assets::PictureMask::Rectangle,
    )? {
        assets::PictureState::Rendered => (),
        assets::PictureState::Invisible => return Ok(Invisible),
        assets::PictureState::Unsupported => return Ok(Unsupported),
    }
    svg.push_str("</svg>");
    Ok(Rendered {
        svg,
        width_emu,
        height_emu,
    })
}

/// Render a slide with locally stored shapes, text and tables.
pub fn render_slide_layout(
    slide_xml: &str,
    width_emu: i64,
    height_emu: i64,
) -> Result<String, BoxError> {
    render_slide_layout_with_charts(slide_xml, width_emu, height_emu, |_| Ok(None))
}

/// The chart resolver receives a relationship ID. It may supply an internal
/// chart part of the same presentation. The renderer uses saved caches only.
pub fn render_slide_layout_with_charts(
    slide_xml: &str,
    width_emu: i64,
    height_emu: i64,
    chart_part: impl FnMut(&str) -> Result<Option<String>, BoxError>,
) -> Result<String, BoxError> {
    render_slide_layout_with_parts(slide_xml, width_emu, height_emu, None, None, chart_part)
}

/// Resolve the positions of slide placeholders from optional package layout
/// and master parts. Only content saved on the slide itself is painted.
pub fn render_slide_layout_with_parts(
    slide_xml: &str,
    width_emu: i64,
    height_emu: i64,
    slide_layout: Option<&str>,
    slide_master: Option<&str>,
    mut chart_part: impl FnMut(&str) -> Result<Option<String>, BoxError>,
) -> Result<String, BoxError> {
    render_slide_layout_with_assets(
        slide_xml,
        width_emu,
        height_emu,
        LayoutParts {
            slide_layout,
            slide_master,
            theme: None,
            theme_overrides: &[],
        },
        |request| match request {
            AssetRequest::Chart(id) => chart_part(id).map(|value| value.map(Asset::Chart)),
            _ => Ok(None),
        },
    )
}

pub(crate) struct LayoutParts<'a> {
    pub slide_layout: Option<&'a str>,
    pub slide_master: Option<&'a str>,
    pub theme: Option<&'a str>,
    pub theme_overrides: &'a [&'a str],
}

pub(crate) fn render_slide_layout_with_assets(
    slide_xml: &str,
    width_emu: i64,
    height_emu: i64,
    parts: LayoutParts<'_>,
    mut asset: impl FnMut(AssetRequest<'_>) -> Result<Option<Asset>, BoxError>,
) -> Result<String, BoxError> {
    if !(1..=MAX_EMU).contains(&width_emu) || !(1..=MAX_EMU).contains(&height_emu) {
        return Err("PowerPoint slide dimensions are outside the supported range.".into());
    }
    let doc = parse_xml(slide_xml)?;
    let root = doc.root_element();
    if !is_element(root, PRESENTATION_NS, "sld") {
        return Err("The source part is not a PowerPoint slide.".into());
    }
    if matches!(root.attribute("show"), Some("0" | "false")) {
        return Err("The source slide is hidden.".into());
    }
    let common = child(root, PRESENTATION_NS, "cSld")
        .ok_or("The PowerPoint slide has no common slide content.")?;
    let tree = child(common, PRESENTATION_NS, "spTree")
        .ok_or("The PowerPoint slide has no shape tree.")?;
    let layout_doc = parts.slide_layout.map(parse_xml).transpose()?;
    let master_doc = parts.slide_master.map(parse_xml).transpose()?;
    let layout_root = layout_doc.as_ref().map(Document::root_element);
    let master_root = master_doc.as_ref().map(Document::root_element);
    let placeholders = PlaceholderFrames {
        layout: placeholder_frames(layout_root, "sldLayout")?,
        master: placeholder_frames(master_root, "sldMaster")?,
    };
    let theme_docs = parts
        .theme
        .into_iter()
        .chain(parts.theme_overrides.iter().copied())
        .map(parse_xml)
        .collect::<Result<Vec<_>, _>>()?;
    let (theme, matrix) = Theme::load(&theme_docs, master_root, layout_root, root)?;
    let (width, height) = (px(width_emu), px(height_emu));
    let mut layout = Layout {
        out: String::new(),
        objects: 0,
        next_definition: 0,
        asset: &mut asset,
        placeholders,
        theme,
        matrix,
    };
    write!(
        layout.out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.3}" height="{height:.3}" viewBox="0 0 {width:.3} {height:.3}" overflow="hidden" role="img">"#
    )?;
    let bg = [
        Some(common),
        layout_root.and_then(|node| child(node, PRESENTATION_NS, "cSld")),
        master_root.and_then(|node| child(node, PRESENTATION_NS, "cSld")),
    ]
    .into_iter()
    .flatten()
    .find_map(|node| child(node, PRESENTATION_NS, "bg"));
    let background =
        if let Some(reference) = bg.and_then(|node| child(node, PRESENTATION_NS, "bgRef")) {
            layout.referenced_fill(reference)?
        } else {
            let props = bg.and_then(|node| child(node, PRESENTATION_NS, "bgPr"));
            layout.note_effects(props, None, false);
            layout.fill(props, Paint::solid("FFFFFF"))?
        };
    write!(
        layout.out,
        r#"<rect width="{width:.3}" height="{height:.3}" {} />"#,
        background.attributes("fill")
    )?;
    layout.container(tree, Matrix::IDENTITY, Paint::None, 0, None)?;
    layout.out.push_str("</svg>\n");
    Ok(layout.out)
}

fn parse_xml(text: &str) -> Result<Document<'_>, BoxError> {
    if text.len() > MAX_XML_BYTES {
        return Err("The drawing XML exceeds 16 MiB.".into());
    }
    Ok(Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 300_000,
            entity_resolver: None,
        },
    )?)
}

fn is_element(node: Xml<'_, '_>, namespaces: &[&str], local: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == local
        && node
            .tag_name()
            .namespace()
            .is_some_and(|u| namespaces.contains(&u))
}

fn child<'a, 'i>(node: Xml<'a, 'i>, namespaces: &[&str], local: &str) -> Option<Xml<'a, 'i>> {
    node.children().find(|&n| is_element(n, namespaces, local))
}

fn drawing<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    child(node, DRAWING_NS, name)
}

fn drawing_choice<'a, 'i>(node: Xml<'a, 'i>, names: &[&str]) -> Option<Xml<'a, 'i>> {
    node.children().find(|child| {
        child
            .tag_name()
            .namespace()
            .is_some_and(|ns| DRAWING_NS.contains(&ns))
            && names.contains(&child.tag_name().name())
    })
}

fn fill_child<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    drawing_choice(
        node,
        &[
            "noFill",
            "solidFill",
            "gradFill",
            "blipFill",
            "pattFill",
            "grpFill",
        ],
    )
}

fn drawing_effects<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    drawing_choice(node, &["effectLst", "effectDag"])
}

fn has_3d(node: Xml<'_, '_>) -> bool {
    drawing_choice(node, &["scene3d", "sp3d"]).is_some()
}

fn scene_child<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    child(node, &[node.tag_name().namespace()?], name)
}

fn is_on(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

fn px(emu: i64) -> f64 {
    emu as f64 / EMU_PER_PX
}

fn length(node: Option<Xml<'_, '_>>, name: &str) -> Option<f64> {
    let value = node?.attribute(name)?.parse::<i64>().ok()?;
    (-MAX_EMU..=MAX_EMU).contains(&value).then(|| px(value))
}

#[derive(Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    x: f64,
    y: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        x: 0.0,
        y: 0.0,
    };

    fn translate(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            ..Self::IDENTITY
        }
    }

    fn scale(a: f64, d: f64) -> Self {
        Self {
            a,
            d,
            ..Self::IDENTITY
        }
    }

    fn rotate(degrees: f64) -> Self {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            ..Self::IDENTITY
        }
    }

    fn then(self, local: Self) -> Self {
        Self {
            a: self.a * local.a + self.c * local.b,
            b: self.b * local.a + self.d * local.b,
            c: self.a * local.c + self.c * local.d,
            d: self.b * local.c + self.d * local.d,
            x: self.a * local.x + self.c * local.y + self.x,
            y: self.b * local.x + self.d * local.y + self.y,
        }
    }

    fn point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.x,
            self.b * x + self.d * y + self.y,
        )
    }

    fn checked(self) -> Result<Self, BoxError> {
        if [self.a, self.b, self.c, self.d]
            .into_iter()
            .any(|component| !component.is_finite() || component.abs() > 65_536.0)
            || [self.x, self.y]
                .into_iter()
                .any(|position| !position.is_finite() || position.abs() > 2_000_000.0)
        {
            return Err("PowerPoint drawing transforms exceed the supported range.".into());
        }
        Ok(self)
    }

    fn attribute(self, out: &mut String) -> std::fmt::Result {
        write!(
            out,
            r#" transform="matrix({:.6} {:.6} {:.6} {:.6} {:.3} {:.3})""#,
            self.a, self.b, self.c, self.d, self.x, self.y
        )
    }
}

#[derive(Clone, Copy)]
struct Frame {
    width: f64,
    height: f64,
    matrix: Matrix,
}

struct PlaceholderFrame {
    kind: Option<String>,
    index: Option<u32>,
    frame: Option<Frame>,
    hidden: bool,
}

struct PlaceholderFrames {
    layout: Vec<PlaceholderFrame>,
    master: Vec<PlaceholderFrame>,
}

impl PlaceholderFrames {
    fn resolve(&self, shape: Xml<'_, '_>) -> Option<Frame> {
        let placeholder = shape_placeholder(shape)?;
        let kind = placeholder.attribute("type");
        let index = placeholder
            .attribute("idx")
            .and_then(|value| value.parse::<u32>().ok());
        let layout = index
            .and_then(|index| {
                self.layout
                    .iter()
                    .find(|candidate| candidate.index == Some(index))
            })
            .or_else(|| match_placeholder(&self.layout, kind));
        if let Some(layout) = layout {
            if layout.hidden {
                return None;
            }
            if layout.frame.is_some() {
                return layout.frame;
            }
        }
        let kind = kind.or_else(|| layout.and_then(|layout| layout.kind.as_deref()));
        match_placeholder(&self.master, kind)
            .filter(|candidate| !candidate.hidden)
            .and_then(|candidate| candidate.frame)
    }
}

fn shape_placeholder<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    child(node, PRESENTATION_NS, "nvSpPr")
        .or_else(|| child(node, PRESENTATION_NS, "nvPicPr"))
        .and_then(|meta| child(meta, PRESENTATION_NS, "nvPr"))
        .and_then(|meta| child(meta, PRESENTATION_NS, "ph"))
}

fn placeholder_family(kind: Option<&str>) -> &str {
    match kind {
        Some("title" | "ctrTitle") => "title",
        None
        | Some(
            "body" | "subTitle" | "obj" | "chart" | "tbl" | "clipArt" | "dgm" | "media" | "pic",
        ) => "body",
        Some(kind) => kind,
    }
}

fn match_placeholder<'a>(
    placeholders: &'a [PlaceholderFrame],
    kind: Option<&str>,
) -> Option<&'a PlaceholderFrame> {
    let exact = kind.unwrap_or("obj");
    let family = placeholder_family(kind);
    placeholders
        .iter()
        .find(|candidate| candidate.kind.as_deref().unwrap_or("obj") == exact)
        .or_else(|| {
            placeholders
                .iter()
                .find(|candidate| placeholder_family(candidate.kind.as_deref()) == family)
        })
}

fn placeholder_frames(
    root: Option<Xml<'_, '_>>,
    kind: &str,
) -> Result<Vec<PlaceholderFrame>, BoxError> {
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    if !is_element(root, PRESENTATION_NS, kind) {
        return Err("A resolved PowerPoint layout or master has the wrong document type.".into());
    }
    let mut placeholders = Vec::new();
    let tree = child(root, PRESENTATION_NS, "cSld")
        .and_then(|common| child(common, PRESENTATION_NS, "spTree"));
    for shape in tree
        .into_iter()
        .flat_map(|node| node.children())
        .filter(|&node| {
            is_element(node, PRESENTATION_NS, "sp") || is_element(node, PRESENTATION_NS, "pic")
        })
    {
        let Some(placeholder) = shape_placeholder(shape) else {
            continue;
        };
        if placeholders.len() >= 1024 {
            return Err("A PowerPoint layout or master exceeds 1024 placeholders.".into());
        }
        let frame = child(shape, PRESENTATION_NS, "spPr")
            .and_then(|properties| drawing(properties, "xfrm"))
            .map(|transform| Frame::resolve(transform, Matrix::IDENTITY))
            .transpose()?;
        let hidden = child(shape, PRESENTATION_NS, "nvSpPr")
            .or_else(|| child(shape, PRESENTATION_NS, "nvPicPr"))
            .and_then(|meta| child(meta, PRESENTATION_NS, "cNvPr"))
            .is_some_and(|meta| is_on(meta.attribute("hidden")));
        placeholders.push(PlaceholderFrame {
            kind: placeholder
                .attribute("type")
                .filter(|kind| kind.len() <= 64)
                .map(str::to_owned),
            index: placeholder
                .attribute("idx")
                .and_then(|value| value.parse().ok()),
            frame,
            hidden,
        });
    }
    Ok(placeholders)
}

impl Frame {
    fn resolve(xfrm: Xml<'_, '_>, parent: Matrix) -> Result<Self, BoxError> {
        let off = drawing(xfrm, "off");
        let ext = drawing(xfrm, "ext");
        let x = length(off, "x").ok_or("Invalid DrawingML x position.")?;
        let y = length(off, "y").ok_or("Invalid DrawingML y position.")?;
        let width = length(ext, "cx")
            .filter(|width| *width >= 0.0)
            .ok_or("Invalid DrawingML width.")?;
        let height = length(ext, "cy")
            .filter(|height| *height >= 0.0)
            .ok_or("Invalid DrawingML height.")?;
        let rotation = xfrm
            .attribute("rot")
            .and_then(|value| value.parse::<i32>().ok());
        let degrees = rotation.unwrap_or(0) as f64 / 60_000.0;
        let horizontal = if is_on(xfrm.attribute("flipH")) {
            -1.0
        } else {
            1.0
        };
        let vertical = if is_on(xfrm.attribute("flipV")) {
            -1.0
        } else {
            1.0
        };
        let matrix = parent
            .then(Matrix::translate(x + width / 2.0, y + height / 2.0))
            .then(Matrix::rotate(degrees))
            .then(Matrix::scale(horizontal, vertical))
            .then(Matrix::translate(-width / 2.0, -height / 2.0))
            .checked()?;
        Ok(Self {
            width,
            height,
            matrix,
        })
    }

    fn child_space(self, xfrm: Xml<'_, '_>) -> Result<Matrix, BoxError> {
        let off = drawing(xfrm, "chOff");
        let ext = drawing(xfrm, "chExt");
        let x = length(off, "x").unwrap_or(0.0);
        let y = length(off, "y").unwrap_or(0.0);
        let width = length(ext, "cx").unwrap_or(self.width);
        let height = length(ext, "cy").unwrap_or(self.height);
        let sx = if width > 0.0 && self.width > 0.0 {
            self.width / width
        } else {
            1.0
        };
        let sy = if height > 0.0 && self.height > 0.0 {
            self.height / height
        } else {
            1.0
        };
        self.matrix
            .then(Matrix::scale(sx, sy))
            .then(Matrix::translate(-x, -y))
            .checked()
    }
}

#[derive(Clone)]
enum Paint {
    None,
    Solid { rgb: String, alpha: f64 },
    Gradient(usize),
}

impl Paint {
    fn solid(rgb: &str) -> Self {
        Self::Solid {
            rgb: rgb.into(),
            alpha: 1.0,
        }
    }

    fn attributes(&self, name: &str) -> String {
        match self {
            Self::None => format!(r#"{name}="none""#),
            Self::Solid { rgb, alpha } => {
                format!(r##"{name}="#{rgb}" {name}-opacity="{alpha:.3}""##)
            }
            Self::Gradient(id) => format!(r##"{name}="url(#g{id})""##),
        }
    }

    fn shaded(&self, light: f64) -> Self {
        let Self::Solid { rgb, alpha } = self else {
            return self.clone();
        };
        let Ok(raw) = u32::from_str_radix(rgb, 16) else {
            return self.clone();
        };
        let channel = |shift: u32| (f64::from((raw >> shift) & 255) * light).round() as u8;
        Self::Solid {
            rgb: format!("{:02X}{:02X}{:02X}", channel(16), channel(8), channel(0)),
            alpha: *alpha,
        }
    }
}

struct Layout<'a, 'style, 'xml, C> {
    out: String,
    objects: usize,
    next_definition: usize,
    asset: &'a mut C,
    placeholders: PlaceholderFrames,
    theme: Theme,
    matrix: StyleMatrix<'style, 'xml>,
}

impl<C: FnMut(AssetRequest<'_>) -> Result<Option<Asset>, BoxError>> Layout<'_, '_, '_, C> {
    fn fill(&mut self, props: Option<Xml<'_, '_>>, fallback: Paint) -> Result<Paint, BoxError> {
        match props.and_then(fill_child) {
            None => Ok(fallback),
            Some(fill) if fill.tag_name().name() == "grpFill" => Ok(fallback),
            Some(fill) => self.paint(fill, None),
        }
    }

    fn referenced_fill(&mut self, reference: Xml<'_, '_>) -> Result<Paint, BoxError> {
        match self.matrix.fill(reference) {
            Ok(Some(style)) => self.paint(style, self.theme.placeholder(reference)),
            Ok(None) => Ok(Paint::None),
            Err(()) => {
                self.note_unsupported("The DrawingML fill style reference could not be resolved.");
                Ok(Paint::None)
            }
        }
    }

    fn paint(&mut self, fill: Xml<'_, '_>, placeholder: Option<Color>) -> Result<Paint, BoxError> {
        let color = |node: Xml<'_, '_>| {
            node.children()
                .find_map(|node| self.theme.color_with_placeholder(node, placeholder))
                .map(Color::paint)
        };
        match fill.tag_name().name() {
            "noFill" => return Ok(Paint::None),
            "solidFill" => {
                if let Some(paint) = color(fill) {
                    return Ok(paint);
                }
            }
            "gradFill" if drawing(fill, "lin").is_some() => {
                if let Some(paint) = self.linear_gradient(fill, placeholder)? {
                    return Ok(paint);
                }
            }
            _ => (),
        }
        self.note_unsupported("The DrawingML fill style uses unsupported paint.");
        Ok(Paint::None)
    }

    fn linear_gradient(
        &mut self,
        gradient: Xml<'_, '_>,
        placeholder: Option<Color>,
    ) -> Result<Option<Paint>, BoxError> {
        let Some(linear) = drawing(gradient, "lin") else {
            return Ok(None);
        };
        let mut stops = Vec::new();
        if let Some(list) = drawing(gradient, "gsLst") {
            for entry in list
                .children()
                .filter(|&node| is_element(node, DRAWING_NS, "gs"))
            {
                let Some(position) = entry.attribute("pos").and_then(|p| p.parse::<u32>().ok())
                else {
                    continue;
                };
                if position <= 100_000 {
                    let Some(Paint::Solid { rgb, alpha }) = entry
                        .children()
                        .find_map(|node| self.theme.color_with_placeholder(node, placeholder))
                        .map(Color::paint)
                    else {
                        return Ok(None);
                    };
                    stops.push((position, rgb, alpha));
                }
                if stops.len() > 128 {
                    return Err("A PowerPoint gradient exceeds 128 stops.".into());
                }
            }
        }
        if stops.len() < 2 {
            return Ok(None);
        }
        stops.sort_by_key(|stop| stop.0);
        let angle = linear
            .attribute("ang")
            .and_then(|a| a.parse::<i32>().ok())
            .unwrap_or(0);
        let (sine, cosine) = (f64::from(angle) / 60_000.0).to_radians().sin_cos();
        let denominator = sine.abs().max(cosine.abs()).max(1e-9) * 2.0;
        let (dx, dy) = (cosine / denominator, sine / denominator);
        let id = self.next_definition;
        self.next_definition += 1;
        write!(
            self.out,
            r#"<defs><linearGradient id="g{id}" x1="{:.5}" y1="{:.5}" x2="{:.5}" y2="{:.5}">"#,
            0.5 - dx,
            0.5 - dy,
            0.5 + dx,
            0.5 + dy
        )?;
        for (position, rgb, alpha) in stops {
            write!(
                self.out,
                r##"<stop offset="{:.5}" stop-color="#{rgb}" stop-opacity="{alpha:.3}" />"##,
                f64::from(position) / 100_000.0
            )?;
        }
        self.out.push_str("</linearGradient></defs>");
        Ok(Some(Paint::Gradient(id)))
    }

    fn note_effects(
        &mut self,
        props: Option<Xml<'_, '_>>,
        reference: Option<Xml<'_, '_>>,
        supported_3d: bool,
    ) {
        let local = props.and_then(drawing_effects);
        let mut unsupported = props.is_some_and(has_3d);
        let effect = match (local, reference) {
            (Some(local), _) => Some(local),
            (None, Some(reference)) => match self.matrix.effect(reference) {
                Ok(style) => {
                    unsupported |= style.is_some_and(has_3d);
                    style.and_then(drawing_effects)
                }
                Err(()) => {
                    self.note_unsupported(
                        "The DrawingML effect style reference could not be resolved.",
                    );
                    return;
                }
            },
            _ => None,
        };
        if (unsupported && !supported_3d)
            || effect.is_some_and(|node| {
                node.tag_name().name() != "effectLst"
                    || node.children().any(|child| child.is_element())
            })
        {
            self.note_unsupported("DrawingML effects and 3D styling are unsupported.");
        }
    }

    fn container(
        &mut self,
        container: Xml<'_, '_>,
        parent: Matrix,
        inherited_fill: Paint,
        depth: usize,
        owner: Option<&str>,
    ) -> Result<(), BoxError> {
        if depth > MAX_DEPTH {
            return Err("PowerPoint shape groups exceed 32 levels.".into());
        }
        let namespace = container.tag_name().namespace();
        let props = scene_child(container, "grpSpPr");
        let matrix = match props.and_then(|node| drawing(node, "xfrm")) {
            Some(transform) if drawing(transform, "off").is_some() => {
                Frame::resolve(transform, parent)?.child_space(transform)?
            }
            _ => parent,
        };
        let group_fill = self.fill(props, inherited_fill)?;
        for node in container.children().filter(|node| node.is_element()) {
            let node = model3d::compatible_slide_frame(node, namespace).unwrap_or(node);
            if node.tag_name().namespace() != namespace {
                continue;
            }
            let kind = node.tag_name().name();
            if owner.is_some() && kind == "graphicFrame" {
                self.out.push_str(r#"<desc data-docredock-status="unsupported">A cached SmartArt shape tree cannot contain additional graphics.</desc>"#);
                continue;
            }
            let meta_kind = match kind {
                "grpSp" => "nvGrpSpPr",
                "sp" => "nvSpPr",
                "cxnSp" => "nvCxnSpPr",
                "graphicFrame" => "nvGraphicFramePr",
                "pic" => "nvPicPr",
                _ => continue,
            };
            let meta = scene_child(node, meta_kind).and_then(|meta| scene_child(meta, "cNvPr"));
            if meta.is_some_and(|meta| is_on(meta.attribute("hidden"))) {
                continue;
            }
            self.objects += 1;
            if self.objects > MAX_OBJECTS {
                return Err("PowerPoint slide exceeds 8192 visible objects.".into());
            }
            if kind == "grpSp" {
                self.container(node, matrix, group_fill.clone(), depth + 1, owner)?;
                continue;
            }
            let props = scene_child(node, "spPr");
            let transform = props
                .and_then(|element| drawing(element, "xfrm"))
                .or_else(|| scene_child(node, "xfrm"));
            let frame = match transform {
                Some(transform) => Frame::resolve(transform, matrix)?,
                None => {
                    if let Some(frame) = owner
                        .is_none()
                        .then(|| self.placeholders.resolve(node))
                        .flatten()
                    {
                        Frame {
                            matrix: matrix.then(frame.matrix).checked()?,
                            ..frame
                        }
                    } else {
                        self.out.push_str(r#"<desc data-docredock-status="unsupported">Object position is unavailable in the slide and its layout.</desc>"#);
                        continue;
                    }
                }
            };
            let group_start = self.out.len();
            self.out.push_str("<g");
            frame.matrix.attribute(&mut self.out)?;
            if let Some(id) = meta
                .and_then(|meta| meta.attribute("id"))
                .and_then(|id| id.parse::<u32>().ok())
            {
                write!(self.out, r#" data-shape-id="{id}""#)?;
            }
            self.out.push('>');
            if let Some(name) = meta.and_then(|meta| meta.attribute("name")) {
                self.out.push_str("<title>");
                escaped(&mut self.out, name);
                self.out.push_str("</title>");
            }
            match kind {
                "sp" | "cxnSp" => self.shape(
                    node,
                    props,
                    frame,
                    &group_fill,
                    kind == "cxnSp",
                    owner,
                    false,
                )?,
                "graphicFrame" => self.graphic(node, frame)?,
                "pic" => {
                    if !self.picture(scene_child(node, "blipFill"), props, frame, owner)? {
                        self.out.truncate(group_start);
                        continue;
                    }
                }
                _ => (),
            }
            self.out.push_str("</g>");
            if self.out.len() > MAX_SVG_BYTES {
                return Err("Rendered PowerPoint slide exceeds 16 MiB.".into());
            }
        }
        Ok(())
    }

    fn shape(
        &mut self,
        node: Xml<'_, '_>,
        props: Option<Xml<'_, '_>>,
        frame: Frame,
        group_fill: &Paint,
        connector: bool,
        owner: Option<&str>,
        has_separate_text: bool,
    ) -> Result<(), BoxError> {
        let style = scene_child(node, "style");
        let font = style.and_then(|style| drawing(style, "fontRef"));
        let default_text_color =
            font.and_then(|font| font.children().find_map(|node| self.theme.color(node)));
        let major_font = font.and_then(|font| font.attribute("idx")) == Some("major");
        let preset = props.and_then(|props| drawing(props, "prstGeom"));
        let custom = props.and_then(|props| drawing(props, "custGeom"));
        let geometry = preset
            .and_then(|p| p.attribute("prst"))
            .unwrap_or(if connector { "line" } else { "rect" });
        let connector = connector
            || matches!(
                geometry,
                "line" | "straightConnector1" | "bentConnector2" | "bentConnector3"
            );
        let effect_ref = style.and_then(|node| drawing(node, "effectRef"));
        let picture_fill = props.and_then(|props| drawing(props, "blipFill"));
        let fill = if connector || picture_fill.is_some() {
            Paint::None
        } else if props.and_then(fill_child).is_some() {
            self.fill(props, group_fill.clone())?
        } else if let Some(reference) = style.and_then(|node| drawing(node, "fillRef")) {
            self.referenced_fill(reference)?
        } else {
            Paint::None
        };
        let line = props.and_then(|node| drawing(node, "ln"));
        let line_attributes = self.line(
            line,
            style.and_then(|node| drawing(node, "lnRef")),
            connector,
        )?;
        let body = scene_child(node, "txBody");
        let depth = if !connector && picture_fill.is_none() && !has_separate_text {
            let inherited =
                effect_ref.and_then(|reference| self.matrix.effect(reference).ok().flatten());
            shape_depth::Scene::read(
                geometry,
                custom,
                frame,
                props,
                inherited,
                &fill,
                &self.theme,
                effect_ref.and_then(|reference| self.theme.placeholder(reference)),
                body,
            )
        } else {
            None
        };
        self.note_effects(props, effect_ref, depth.is_some());
        if let Some(depth) = depth {
            depth.render(&mut self.out, &line_attributes)?;
            if let (Some(body), Some(matrix)) = (body, depth.text_matrix()) {
                self.out.push_str(r#"<g data-drawingml-depth-text="""#);
                matrix.attribute(&mut self.out)?;
                self.out.push('>');
                text::render(
                    &mut self.out,
                    body,
                    frame.width,
                    frame.height,
                    &self.theme,
                    major_font,
                    default_text_color.as_ref(),
                )?;
                self.out.push_str("</g>");
            }
            return Ok(());
        }
        let style = format!("{} {line_attributes}", fill.attributes("fill"));
        if picture_fill.is_some() && !connector {
            self.picture(picture_fill, props, frame, owner)?;
        }
        if let Some(geometry) = custom {
            if !custom_path(&mut self.out, geometry, frame, &style)? {
                self.unsupported(
                    frame,
                    "Custom geometry contains unsupported DrawingML paths.",
                )?;
            }
        } else if !preset_path(&mut self.out, preset, geometry, frame, &style)? {
            self.unsupported(
                frame,
                "This DrawingML preset is not part of the Rust layout renderer.",
            )?;
        }
        if let Some(body) = body {
            text::render(
                &mut self.out,
                body,
                frame.width,
                frame.height,
                &self.theme,
                major_font,
                default_text_color.as_ref(),
            )?;
        }
        Ok(())
    }

    fn line(
        &mut self,
        local: Option<Xml<'_, '_>>,
        reference: Option<Xml<'_, '_>>,
        connector: bool,
    ) -> Result<String, BoxError> {
        let local_fill = local.and_then(fill_child);
        if local_fill.is_some_and(|fill| fill.tag_name().name() == "noFill") {
            return Ok(Paint::None.attributes("stroke"));
        }
        let style = match reference.map(|reference| self.matrix.line(reference)) {
            Some(Ok(Some(line))) if is_element(line, DRAWING_NS, "ln") => Some(line),
            Some(Err(())) | Some(Ok(Some(_))) => {
                self.note_unsupported("The DrawingML line style reference could not be resolved.");
                None
            }
            _ => None,
        };
        let stroke = if let Some(fill) = local_fill {
            self.paint(fill, None)?
        } else if let Some(fill) = style.and_then(fill_child) {
            self.paint(
                fill,
                reference.and_then(|reference| self.theme.placeholder(reference)),
            )?
        } else if reference.is_none() && (connector || local.is_some()) {
            Paint::solid("242424")
        } else {
            Paint::None
        };
        let width = length(local, "w")
            .or_else(|| length(style, "w"))
            .filter(|value| *value > 0.0)
            .unwrap_or(1.0);
        let property = |names: &[&str]| {
            local
                .and_then(|line| drawing_choice(line, names))
                .or_else(|| style.and_then(|line| drawing_choice(line, names)))
        };
        let attribute = |name| {
            local
                .and_then(|line| line.attribute(name))
                .or_else(|| style.and_then(|line| line.attribute(name)))
        };
        let dash = dash_pattern(property(&["prstDash", "custDash"]), width);
        let cap = match attribute("cap") {
            Some("rnd") => r#" stroke-linecap="round""#,
            Some("sq") => r#" stroke-linecap="square""#,
            _ => "",
        };
        let join = match property(&["round", "bevel", "miter"]).map(|node| node.tag_name().name()) {
            Some("round") => r#" stroke-linejoin="round""#,
            Some("bevel") => r#" stroke-linejoin="bevel""#,
            _ => "",
        };
        if matches!(
            attribute("cmpd"),
            Some("dbl" | "thickThin" | "thinThick" | "tri")
        ) || attribute("algn") == Some("in")
        {
            self.note_unsupported("DrawingML compound or inset lines are unsupported.");
        }
        let markers = if connector && !matches!(stroke, Paint::None) {
            self.connector_markers(property(&["headEnd"]), property(&["tailEnd"]), &stroke)?
        } else {
            String::new()
        };
        Ok(format!(
            "{} stroke-width=\"{width:.3}\"{dash}{cap}{join}{markers}",
            stroke.attributes("stroke")
        ))
    }

    fn connector_markers(
        &mut self,
        head: Option<Xml<'_, '_>>,
        tail: Option<Xml<'_, '_>>,
        stroke: &Paint,
    ) -> Result<String, BoxError> {
        let mut attributes = String::new();
        for (end, edge) in [(head, "start"), (tail, "end")] {
            let Some(end) = end else {
                continue;
            };
            let (path, filled) = match end.attribute("type") {
                Some("triangle") => ("M 0 0 L 10 5 L 0 10 Z", true),
                Some("stealth") => ("M 0 0 L 10 5 L 0 10 L 3 5 Z", true),
                Some("diamond") => ("M 0 5 L 5 0 L 10 5 L 5 10 Z", true),
                Some("oval") => ("M 0 5 A 5 5 0 1 1 10 5 A 5 5 0 1 1 0 5 Z", true),
                Some("arrow") => ("M 0 0 L 10 5 L 0 10", false),
                _ => continue,
            };
            let scale = |name| match end.attribute(name) {
                Some("sm") => 3.0,
                Some("lg") => 7.0,
                _ => 5.0,
            };
            let id = self.next_definition;
            self.next_definition += 1;
            let (width, height) = (scale("len"), scale("w"));
            let paint = if filled {
                stroke.attributes("fill")
            } else {
                format!(
                    r#"fill="none" {} stroke-width="1.5""#,
                    stroke.attributes("stroke")
                )
            };
            write!(
                self.out,
                r#"<defs><marker id="a{id}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="{width:.1}" markerHeight="{height:.1}" preserveAspectRatio="none" orient="auto-start-reverse"><path d="{path}" {paint} /></marker></defs>"#,
            )?;
            write!(attributes, r##" marker-{edge}="url(#a{id})""##)?;
        }
        Ok(attributes)
    }

    fn graphic(&mut self, node: Xml<'_, '_>, frame: Frame) -> Result<(), BoxError> {
        let data = drawing(node, "graphic").and_then(|node| drawing(node, "graphicData"));
        let Some(data) = data else {
            return self.unsupported(frame, "This graphic frame has no DrawingML content.");
        };
        if let Some(model) = model3d::reference(data) {
            if model3d::render(&mut self.out, model, frame, self.asset)? {
                return Ok(());
            }
            return self.unsupported(
                frame,
                "The embedded 3D model has no supported mesh or saved preview.",
            );
        }
        if let Some(table) = drawing(data, "tbl") {
            self.table(table, frame)?;
            return Ok(());
        }
        if let Some(reference) = child(data, CHART_NS, "chart") {
            let id = assets::relationship(reference, "id");
            if let Some(id) = id {
                if let Some(Asset::Chart(xml)) = (self.asset)(AssetRequest::Chart(id))? {
                    if chart::render(&mut self.out, &xml, frame, &self.theme)? {
                        return Ok(());
                    }
                }
            }
            return self.unsupported(frame, "The chart has no supported saved plot data.");
        }
        if let Some(relationships) = child(data, DIAGRAM_NS, "relIds") {
            if let Some(id) = assets::relationship(relationships, "dm") {
                if let Some(Asset::SmartArt { part, xml }) =
                    (self.asset)(AssetRequest::SmartArt(id))?
                {
                    if self.smartart(&part, &xml, frame)? {
                        return Ok(());
                    }
                }
                if let Some(layout) = assets::relationship(relationships, "lo") {
                    if let Some(Asset::SmartArtModel { data, layout }) =
                        (self.asset)(AssetRequest::SmartArtModel { data: id, layout })?
                    {
                        if diagram::render(&mut self.out, &data, &layout, frame, &self.theme)? {
                            return Ok(());
                        }
                        return self.unsupported(frame, "SmartArt has no usable saved drawing. Its source layout or data is unsupported.");
                    }
                }
            }
            return self.unsupported(frame, "SmartArt has no usable saved drawing.");
        }
        self.unsupported(
            frame,
            "Support for this graphic frame has not been implemented.",
        )
    }

    fn picture(
        &mut self,
        fill: Option<Xml<'_, '_>>,
        props: Option<Xml<'_, '_>>,
        frame: Frame,
        owner: Option<&str>,
    ) -> Result<bool, BoxError> {
        let unsupported =
            |layout: &mut Self, message| layout.unsupported(frame, message).map(|()| true);
        let Some(fill) = fill else {
            return unsupported(self, "This picture has no image fill.");
        };
        match assets::opacity(fill) {
            Some(0.0) => return Ok(false),
            Some(_) => (),
            None => {
                return unsupported(self, "The embedded picture uses unsupported image effects.")
            }
        }
        let Some(id) = drawing(fill, "blip").and_then(|blip| assets::relationship(blip, "embed"))
        else {
            return unsupported(self, "Linked pictures are excluded from offline previews.");
        };
        let preset = props.and_then(|props| drawing(props, "prstGeom"));
        let custom = props.and_then(|props| drawing(props, "custGeom"));
        let geometry = preset
            .and_then(|preset| preset.attribute("prst"))
            .unwrap_or("rect");
        let mask = match (custom.is_none(), geometry) {
            (true, "rect" | "flowChartProcess") => assets::PictureMask::Rectangle,
            (true, "ellipse") => assets::PictureMask::Ellipse,
            (true, "roundRect") => assets::PictureMask::RoundRectangle(
                frame.width.min(frame.height)
                    * f64::from(adjustment(preset, "adj", 16_667).clamp(0, 50_000))
                    / 100_000.0,
            ),
            _ => return unsupported(self, "The embedded picture uses an unsupported shape mask."),
        };
        let Some(Asset::Picture(bytes)) = (self.asset)(AssetRequest::Picture {
            relationship: id,
            owner,
        })?
        else {
            return unsupported(self, "The embedded picture is unavailable or unsupported.");
        };
        let start = self.out.len();
        let clipped = !matches!(mask, assets::PictureMask::Rectangle);
        if clipped {
            let id = self.next_definition;
            self.next_definition += 1;
            let mut path = String::new();
            preset_path(&mut path, preset, geometry, frame, "")?;
            write!(
                self.out,
                r##"<defs><clipPath id="i{id}">{path}</clipPath></defs><g clip-path="url(#i{id})">"##
            )?;
        }
        match assets::write_picture(&mut self.out, &bytes, fill, frame, mask)? {
            assets::PictureState::Rendered => (),
            assets::PictureState::Invisible => {
                self.out.truncate(start);
                return Ok(false);
            }
            assets::PictureState::Unsupported => {
                self.out.truncate(start);
                return unsupported(
                    self,
                    "The embedded picture format, crop, or tile settings are unsupported.",
                );
            }
        }
        if clipped {
            self.out.push_str("</g>");
        }
        Ok(true)
    }

    fn smartart(&mut self, part: &str, xml: &str, frame: Frame) -> Result<bool, BoxError> {
        let Ok(document) = parse_xml(xml) else {
            return Ok(false);
        };
        let root = document.root_element();
        if !is_element(root, &[DIAGRAM_DRAWING_NS], "drawing") {
            return Ok(false);
        }
        let Some(tree) = scene_child(root, "spTree") else {
            return Ok(false);
        };
        let transform = scene_child(tree, "grpSpPr").and_then(|props| drawing(props, "xfrm"));
        let bounds = transform.and_then(|transform| {
            let ext = drawing(transform, "ext");
            let width = length(ext, "cx")?;
            let height = length(ext, "cy")?;
            if width <= 0.0 || height <= 0.0 {
                return None;
            }
            let off = drawing(transform, "off");
            let x = length(off, "x").unwrap_or(0.0);
            let y = length(off, "y").unwrap_or(0.0);
            Some([x, y, x + width, y + height])
        });
        let [x, y, x2, y2] = match bounds {
            Some(value) => value,
            None => {
                let mut has_hidden = false;
                let Some(value) =
                    diagram_bounds(tree, Matrix::IDENTITY, &mut 0, &mut has_hidden, 0)?
                else {
                    // A saved tree containing hidden shapes may be an intentional blank.
                    return Ok(has_hidden);
                };
                value
            }
        };
        let (width, height) = (x2 - x, y2 - y);
        if width <= 0.0 || height <= 0.0 || frame.width <= 0.0 || frame.height <= 0.0 {
            return Ok(false);
        }
        write!(
            self.out,
            r#"<svg data-docredock-kind="smartart" width="{:.3}" height="{:.3}" viewBox="{x:.3} {y:.3} {width:.3} {height:.3}" overflow="hidden" preserveAspectRatio="none">"#,
            frame.width, frame.height
        )?;
        self.container(tree, Matrix::IDENTITY, Paint::None, 0, Some(part))?;
        self.out.push_str("</svg>");
        Ok(true)
    }

    fn unsupported(&mut self, frame: Frame, message: &str) -> Result<(), BoxError> {
        let (width, height) = (frame.width, frame.height);
        self.note_unsupported(message);
        write!(
            self.out,
            r##"<rect width="{width:.3}" height="{height:.3}" fill="none" stroke="#848484" stroke-dasharray="4 3" />"##
        )?;
        Ok(())
    }

    fn note_unsupported(&mut self, message: &str) {
        self.out
            .push_str(r#"<desc data-docredock-status="unsupported">"#);
        escaped(&mut self.out, message);
        self.out.push_str("</desc>");
    }

    fn table(&mut self, table: Xml<'_, '_>, frame: Frame) -> Result<(), BoxError> {
        let Some(grid) = drawing(table, "tblGrid") else {
            return self.unsupported(frame, "The DrawingML table has no column grid.");
        };
        let columns = scale_grid(
            grid.children()
                .filter(|&node| is_element(node, DRAWING_NS, "gridCol"))
                .map(|node| length(Some(node), "w").unwrap_or(0.0)),
            frame.width,
        )?;
        let rows: Vec<_> = table
            .children()
            .filter(|&node| is_element(node, DRAWING_NS, "tr"))
            .take(1025)
            .collect();
        let row_grid = scale_grid(
            rows.iter()
                .map(|node| length(Some(*node), "h").unwrap_or(0.0)),
            frame.height,
        )?;
        if rows.len().saturating_mul(columns.len()) > 16_384 {
            return Err("PowerPoint table exceeds 16,384 grid cells.".into());
        }

        self.out.push_str(r#"<g data-docredock-kind="table">"#);
        for (row_index, row) in rows.into_iter().enumerate() {
            let mut col = 0;
            for cell in row
                .children()
                .filter(|&node| is_element(node, DRAWING_NS, "tc"))
            {
                if col >= columns.len() {
                    return Err("PowerPoint table row exceeds its column grid.".into());
                }
                if is_on(cell.attribute("hMerge")) || is_on(cell.attribute("vMerge")) {
                    col += 1;
                    continue;
                }
                let col_span = span(cell, "gridSpan", columns.len() - col);
                let row_span = span(cell, "rowSpan", row_grid.len() - row_index);
                let (x, y) = (columns[col].0, row_grid[row_index].0);
                let width = columns[col..col + col_span]
                    .iter()
                    .map(|(_, w)| w)
                    .sum::<f64>();
                let height = row_grid[row_index..row_index + row_span]
                    .iter()
                    .map(|(_, h)| h)
                    .sum::<f64>();
                write!(self.out, r#"<g transform="translate({x:.3} {y:.3})">"#)?;
                let props = drawing(cell, "tcPr");
                let fill = self.fill(props, Paint::solid("FFFFFF"))?;
                write!(
                    self.out,
                    r##"<rect width="{width:.3}" height="{height:.3}" {} stroke="#B8BCC4" stroke-width="0.750" />"##,
                    fill.attributes("fill")
                )?;
                if let Some(body) = drawing(cell, "txBody") {
                    text::render(&mut self.out, body, width, height, &self.theme, false, None)?;
                }
                self.out.push_str("</g>");
                // The grid keeps a cell at each coordinate. Merge continuations
                // appear later as explicit hMerge/vMerge cells.
                col += 1;
                if self.out.len() > MAX_SVG_BYTES {
                    return Err("Rendered PowerPoint slide exceeds 16 MiB.".into());
                }
            }
        }
        self.out.push_str("</g>");
        Ok(())
    }
}

fn diagram_bounds(
    tree: Xml<'_, '_>,
    parent: Matrix,
    count: &mut usize,
    has_hidden: &mut bool,
    depth: usize,
) -> Result<Option<[f64; 4]>, BoxError> {
    if depth > MAX_DEPTH {
        return Err("SmartArt shape groups exceed 32 levels.".into());
    }
    let matrix = match scene_child(tree, "grpSpPr").and_then(|node| drawing(node, "xfrm")) {
        Some(transform) if drawing(transform, "off").is_some() => {
            Frame::resolve(transform, parent)?.child_space(transform)?
        }
        _ => parent,
    };
    let mut bounds: Option<[f64; 4]> = None;
    for shape in tree.children().filter(|node| node.is_element()) {
        let kind = shape.tag_name().name();
        let meta = match kind {
            "sp" => "nvSpPr",
            "grpSp" => "nvGrpSpPr",
            "cxnSp" => "nvCxnSpPr",
            "pic" => "nvPicPr",
            _ => continue,
        };
        if shape.tag_name().namespace() != Some(DIAGRAM_DRAWING_NS) {
            continue;
        }
        if scene_child(shape, meta)
            .and_then(|node| scene_child(node, "cNvPr"))
            .is_some_and(|node| is_on(node.attribute("hidden")))
        {
            *has_hidden = true;
            continue;
        }
        *count += 1;
        if *count > MAX_OBJECTS {
            return Err("SmartArt exceeds 8192 visible objects.".into());
        }
        let child_bounds = if kind == "grpSp" {
            diagram_bounds(shape, matrix, count, has_hidden, depth + 1)?
        } else if let Some(transform) =
            scene_child(shape, "spPr").and_then(|props| drawing(props, "xfrm"))
        {
            let frame = Frame::resolve(transform, matrix)?;
            let mut points = [
                (0.0, 0.0),
                (frame.width, 0.0),
                (frame.width, frame.height),
                (0.0, frame.height),
            ]
            .into_iter()
            .map(|(x, y)| frame.matrix.point(x, y));
            let (x, y) = points.next().unwrap();
            Some(
                points.fold([x, y, x, y], |[left, top, right, bottom], (x, y)| {
                    [left.min(x), top.min(y), right.max(x), bottom.max(y)]
                }),
            )
        } else {
            None
        };
        if let Some([left, top, right, bottom]) = child_bounds {
            bounds = Some(match bounds {
                Some([x, y, x2, y2]) => [x.min(left), y.min(top), x2.max(right), y2.max(bottom)],
                None => [left, top, right, bottom],
            });
        }
    }
    Ok(bounds)
}

fn scale_grid(
    sizes: impl Iterator<Item = f64>,
    frame_extent: f64,
) -> Result<Vec<(f64, f64)>, BoxError> {
    let sizes: Vec<_> = sizes.take(1025).collect();
    if sizes.is_empty() || sizes.len() > 1024 {
        return Err("A PowerPoint table grid must have 1–1024 rows or columns.".into());
    }
    if sizes.iter().any(|size| *size < 0.0) {
        return Err("PowerPoint table rows and columns cannot have negative sizes.".into());
    }
    let sum: f64 = sizes.iter().sum();
    let count = sizes.len() as f64;
    let mut position = 0.0;
    Ok(sizes
        .into_iter()
        .map(|size| {
            let extent = if sum > 0.0 {
                size * (frame_extent / sum)
            } else {
                frame_extent / count
            };
            let item = (position, extent);
            position += extent;
            item
        })
        .collect())
}

fn span(node: Xml<'_, '_>, name: &str, maximum: usize) -> usize {
    node.attribute(name)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, maximum)
}

fn dash_pattern(dash: Option<Xml<'_, '_>>, width: f64) -> String {
    let Some(dash) = dash else {
        return String::new();
    };
    if dash.tag_name().name() == "custDash" {
        let values: Vec<_> = dash
            .children()
            .filter(|&node| is_element(node, DRAWING_NS, "ds"))
            .take(65)
            .filter_map(|node| {
                let value = |name| {
                    theme::percentage(node.attribute(name)?)
                        .filter(|value| (0.0..=1_000.0).contains(value))
                };
                Some(format!(
                    "{:.3} {:.3}",
                    width * value("d")?,
                    width * value("sp")?
                ))
            })
            .collect();
        return if (1..=64).contains(&values.len()) {
            format!(r#" stroke-dasharray="{}""#, values.join(" "))
        } else {
            String::new()
        };
    }
    let pattern: &[f64] = match dash.attribute("val") {
        Some("dot" | "sysDot") => &[1.0, 2.0],
        Some("dash" | "sysDash") => &[3.0, 2.0],
        Some("lgDash") => &[7.0, 3.0],
        Some("dashDot" | "sysDashDot") => &[3.0, 2.0, 1.0, 2.0],
        Some("lgDashDot") => &[7.0, 3.0, 1.0, 3.0],
        Some("lgDashDotDot" | "sysDashDotDot") => &[7.0, 3.0, 1.0, 3.0, 1.0, 3.0],
        _ => return String::new(),
    };
    let values = pattern
        .iter()
        .map(|segment| format!("{:.3}", width * segment))
        .collect::<Vec<_>>()
        .join(" ");
    format!(r#" stroke-dasharray="{values}""#)
}

fn preset_path(
    out: &mut String,
    preset: Option<Xml<'_, '_>>,
    geometry: &str,
    frame: Frame,
    style: &str,
) -> Result<bool, BoxError> {
    let (w, h) = (frame.width, frame.height);
    let (cx, cy) = (w / 2.0, h / 2.0);
    match geometry {
        "ellipse" => {
            write!(
                out,
                r#"<ellipse cx="{cx:.3}" cy="{cy:.3}" rx="{cx:.3}" ry="{cy:.3}" {style} />"#
            )?;
            return Ok(true);
        }
        "rect" | "flowChartProcess" | "roundRect" | "flowChartTerminator" => {
            let mut radius = 0.0;
            if geometry == "roundRect" {
                let adjustment = adjustment(preset, "adj", 16_667).clamp(0, 50_000);
                radius = w.min(h) * f64::from(adjustment) / 100_000.0;
            } else if geometry == "flowChartTerminator" {
                radius = w.min(h) / 2.0;
            }
            write!(
                out,
                r#"<rect width="{w:.3}" height="{h:.3}" rx="{radius:.3}" {style} />"#
            )?;
            return Ok(true);
        }
        _ => (),
    }
    let points = match geometry {
        "line" | "straightConnector1" => format!("M 0 0 L {w:.3} {h:.3}"),
        "bentConnector2" => format!("M 0 0 L {w:.3} 0 L {w:.3} {h:.3}"),
        "bentConnector3" => {
            let offset = f64::from(adjustment(preset, "adj1", 50_000)) / 100_000.0;
            let turn = (w * offset).clamp(-2_000_000.0, 2_000_000.0);
            format!("M 0 0 L {turn:.3} 0 L {turn:.3} {h:.3} L {w:.3} {h:.3}")
        }
        "triangle" => format!("M {cx:.3} 0 L {w:.3} {h:.3} L 0 {h:.3} Z"),
        "rtTriangle" => format!("M 0 0 L {w:.3} {h:.3} L 0 {h:.3} Z"),
        "diamond" | "flowChartDecision" => {
            format!("M {cx:.3} 0 L {w:.3} {cy:.3} L {cx:.3} {h:.3} L 0 {cy:.3} Z")
        }
        "flowChartPredefinedProcess" => {
            let left = w / 8.0;
            let right = w - left;
            format!("M 0 0 H {w:.3} V {h:.3} H 0 Z M {left:.3} 0 V {h:.3} M {right:.3} 0 V {h:.3}")
        }
        "leftRightArrow" => {
            let shaft = f64::from(adjustment(preset, "adj1", 50_000).clamp(0, 100_000)) / 200_000.0;
            let head = f64::from(adjustment(preset, "adj2", 50_000).max(0)) / 100_000.0;
            let left = (w.min(h) * head).min(w / 2.0);
            let right = w - left;
            let low = cy - h * shaft;
            let high = cy + h * shaft;
            format!("M 0 {cy:.3} L {left:.3} 0 V {low:.3} H {right:.3} V 0 L {w:.3} {cy:.3} L {right:.3} {h:.3} V {high:.3} H {left:.3} V {h:.3} Z")
        }
        "chevron" => {
            let offset = f64::from(adjustment(preset, "adj", 50_000).max(0)) / 100_000.0;
            let head = (w.min(h) * offset).min(w);
            let base = w - head;
            format!("M 0 0 L {base:.3} 0 L {w:.3} {cy:.3} L {base:.3} {h:.3} L 0 {h:.3} L {head:.3} {cy:.3} Z")
        }
        "rightArrow" | "leftArrow" | "upArrow" | "downArrow" => arrow_path(preset, geometry, w, h)?,
        _ => return Ok(false),
    };
    write!(out, r#"<path d="{points}" {style} />"#)?;
    Ok(true)
}

fn adjustment(preset: Option<Xml<'_, '_>>, name: &str, default: i32) -> i32 {
    preset
        .and_then(|node| drawing(node, "avLst"))
        .and_then(|node| {
            node.children()
                .find(|&gd| is_element(gd, DRAWING_NS, "gd") && gd.attribute("name") == Some(name))
        })
        .and_then(|node| {
            node.attribute("fmla")?
                .strip_prefix("val ")?
                .parse::<i32>()
                .ok()
        })
        .unwrap_or(default)
}

fn arrow_path(
    preset: Option<Xml<'_, '_>>,
    direction: &str,
    width: f64,
    height: f64,
) -> Result<String, BoxError> {
    let (length, breadth) = if matches!(direction, "upArrow" | "downArrow") {
        (height, width)
    } else {
        (width, height)
    };
    let shaft = f64::from(adjustment(preset, "adj1", 50_000).clamp(0, 100_000)) / 200_000.0;
    let head = f64::from(adjustment(preset, "adj2", 50_000).max(0)) / 100_000.0;
    let middle = breadth / 2.0;
    let start = length - (length.min(breadth) * head).min(length);
    let low = middle - breadth * shaft;
    let high = middle + breadth * shaft;
    let points = [
        (0.0, low),
        (start, low),
        (start, 0.0),
        (length, middle),
        (start, breadth),
        (start, high),
        (0.0, high),
    ];
    let mut path = String::new();
    for (index, (a, b)) in points.into_iter().enumerate() {
        let (x, y) = match direction {
            "leftArrow" => (width - a, b),
            "upArrow" => (b, height - a),
            "downArrow" => (b, a),
            _ => (a, b),
        };
        let command = if index == 0 { 'M' } else { 'L' };
        write!(path, "{command} {x:.3} {y:.3} ")?;
    }
    path.push('Z');
    Ok(path)
}

fn custom_path(
    out: &mut String,
    geometry: Xml<'_, '_>,
    frame: Frame,
    style: &str,
) -> Result<bool, BoxError> {
    let Some(list) = drawing(geometry, "pathLst") else {
        return Ok(false);
    };
    let mut rendered = String::new();
    for path in list
        .children()
        .filter(|&node| is_element(node, DRAWING_NS, "path"))
    {
        let (Some(w), Some(h)) = (length(Some(path), "w"), length(Some(path), "h")) else {
            return Ok(false);
        };
        if w <= 0.0
            || h <= 0.0
            || path.attribute("fill") == Some("none")
            || path.attribute("stroke") == Some("0")
        {
            return Ok(false);
        }
        let mut commands = String::new();
        for command in path.children().filter(|node| node.is_element()) {
            let (letter, count) = match command.tag_name().name() {
                "moveTo" => ('M', 1),
                "lnTo" => ('L', 1),
                "quadBezTo" => ('Q', 2),
                "cubicBezTo" => ('C', 3),
                "close" => ('Z', 0),
                _ => return Ok(false),
            };
            write!(commands, " {letter}")?;
            let mut points = command
                .children()
                .filter(|&node| is_element(node, DRAWING_NS, "pt"));
            for _ in 0..count {
                let Some(point) = points.next() else {
                    return Ok(false);
                };
                let (Some(x), Some(y)) = (length(Some(point), "x"), length(Some(point), "y"))
                else {
                    return Ok(false);
                };
                write!(
                    commands,
                    " {:.3} {:.3}",
                    (x / w) * frame.width,
                    (y / h) * frame.height
                )?;
            }
            if points.next().is_some() {
                return Ok(false);
            }
        }
        if !commands.is_empty() {
            write!(rendered, r#"<path d="{commands}" {style} />"#)?;
        }
        if rendered.len() > MAX_SVG_BYTES {
            return Err("Rendered PowerPoint drawing exceeds 16 MiB.".into());
        }
    }
    if rendered.is_empty() {
        return Ok(false);
    }
    out.push_str(&rendered);
    Ok(true)
}

fn escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::*;

    const XML_NS: &str = r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

    fn slide(objects: &str) -> String {
        format!(r#"<p:sld {XML_NS}><p:cSld><p:spTree>{objects}</p:spTree></p:cSld></p:sld>"#)
    }

    #[test]
    fn preserves_source_stacking_group_geometry_and_visibility() {
        let body = r#"
        <p:sp><p:nvSpPr><p:cNvPr id="1" name="saved &amp; visible" /></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="95250" y="190500"/><a:ext cx="190500" cy="95250"/></a:xfrm>
          <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="205070"/></a:solidFill></p:spPr>
        </p:sp>
        <p:grpSp><p:nvGrpSpPr><p:cNvPr id="5" name="group"/></p:nvGrpSpPr>
          <p:grpSpPr><a:xfrm><a:off x="95250" y="190500"/><a:ext cx="1905000" cy="952500"/>
               <a:chOff x="47625" y="95250"/><a:chExt cx="952500" cy="952500"/></a:xfrm></p:grpSpPr>
          <p:sp><p:nvSpPr><p:cNvPr id="2" name="Rotated"/></p:nvSpPr>
            <p:spPr><a:xfrm rot="5400000"><a:off x="190500" y="285750"/><a:ext cx="381000" cy="190500"/></a:xfrm>
              <a:prstGeom prst="ellipse"/><a:solidFill><a:srgbClr val="bb4400"><a:alpha val="75000"/></a:srgbClr></a:solidFill></p:spPr>
            <p:txBody><a:bodyPr/><a:p><a:r><a:rPr b="1" sz="1200"/><a:t>日本語</a:t></a:r>
              <a:br/><a:fld><a:t>Cached field</a:t></a:fld></a:p></p:txBody>
          </p:sp>
        </p:grpSp>
        <p:grpSp><p:nvGrpSpPr><p:cNvPr id="8" name="hidden-group" hidden="true"/></p:nvGrpSpPr>
          <p:sp><p:nvSpPr><p:cNvPr id="9" name="hidden-child"/></p:nvSpPr></p:sp>
        </p:grpSp>
        <p:sp><p:nvSpPr><p:cNvPr id="3" name="hidden-shape" hidden="1"/></p:nvSpPr></p:sp>"#;
        let svg = render_slide_layout(&slide(body), 3_810_000, 1_905_000).unwrap();
        let parsed = Document::parse(&svg).unwrap();
        assert_eq!(
            parsed.root_element().attribute("viewBox"),
            Some("0 0 400.000 200.000")
        );
        let groups: Vec<_> = parsed
            .descendants()
            .filter(|node| node.attribute("data-shape-id").is_some())
            .collect();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].attribute("data-shape-id"), Some("1"));
        assert_eq!(
            groups[0].attribute("transform"),
            Some("matrix(1.000000 0.000000 0.000000 1.000000 10.000 20.000)")
        );
        assert_eq!(groups[1].attribute("data-shape-id"), Some("2"));
        assert_eq!(
            groups[1].attribute("transform"),
            Some("matrix(0.000000 1.000000 -2.000000 0.000000 100.000 30.000)")
        );
        assert!(svg.contains(r##"fill="#BB4400" fill-opacity="0.750""##));
        assert!(svg.contains(r#"font-size="16.000""#));
        assert!(svg.contains(r#"font-weight="bold""#));
        assert!(svg.contains("日本語") && svg.contains("Cached field"));
        assert!(
            !svg.contains("hidden-group")
                && !svg.contains("hidden-child")
                && !svg.contains("hidden-shape")
        );
    }

    #[test]
    fn renders_adjusted_arrows_and_bent_connectors() {
        let body = r#"
        <p:sp><p:nvSpPr><p:cNvPr id="1" name="Arrow"/></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="381000" cy="190500"/></a:xfrm>
          <a:prstGeom prst="rightArrow"><a:avLst><a:gd name="adj2" fmla="val 75000"/></a:avLst></a:prstGeom>
          <a:solidFill><a:srgbClr val="205070"/></a:solidFill></p:spPr>
        </p:sp>
        <p:cxnSp><p:nvCxnSpPr><p:cNvPr id="2" name="Connector"/></p:nvCxnSpPr>
          <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="381000" cy="190500"/></a:xfrm>
          <a:prstGeom prst="bentConnector3"><a:avLst><a:gd name="adj1" fmla="val 25000"/></a:avLst></a:prstGeom>
          <a:ln w="19050"><a:solidFill><a:srgbClr val="ff0000"/></a:solidFill>
          <a:tailEnd type="triangle" w="sm"/></a:ln></p:spPr>
        </p:cxnSp>"#;
        let svg = render_slide_layout(&slide(body), 3_810_000, 1_905_000).unwrap();
        assert!(svg.contains("M 0.000 5.000 L 25.000 5.000 L 25.000 0.000 L 40.000 10.000"));
        assert!(svg.contains("M 0 0 L 10.000 0 L 10.000 20.000 L 40.000 20.000"));
        assert!(svg.contains(r##"marker-end="url(#a0)""##));
        assert!(svg.contains(r#"markerHeight="3.0""#));
        assert!(Document::parse(&svg).is_ok());
    }

    #[test]
    fn renders_the_grid_and_geometry_of_merged_drawing_tables() {
        let body = r#"
          <p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="10" name="Table"/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="0" y="0"/><a:ext cx="1905000" cy="952500"/></p:xfrm>
          <a:graphic><a:graphicData><a:tbl><a:tblGrid><a:gridCol w="476250"/><a:gridCol w="1428750"/></a:tblGrid>
          <a:tr h="381000">
            <a:tc gridSpan="2"><a:txBody><a:p><a:r><a:t>Header</a:t></a:r></a:p></a:txBody>
              <a:tcPr><a:solidFill><a:srgbClr val="FFFEEE"/></a:solidFill></a:tcPr></a:tc>
            <a:tc hMerge="1"><a:txBody><a:p><a:r><a:t>Covered</a:t></a:r></a:p></a:txBody></a:tc>
          </a:tr>
          <a:tr h="571500">
            <a:tc><a:txBody><a:p><a:r><a:t>Left</a:t></a:r></a:p></a:txBody></a:tc>
            <a:tc><a:txBody><a:p><a:r><a:t>Right</a:t></a:r></a:p></a:txBody></a:tc>
          </a:tr></a:tbl></a:graphicData></a:graphic>
          </p:graphicFrame>"#;
        let svg = render_slide_layout(&slide(body), 3_810_000, 1_905_000).unwrap();
        assert!(svg.contains(r#"data-docredock-kind="table""#));
        assert!(svg.contains(r##"width="200.000" height="40.000" fill="#FFFEEE""##));
        assert!(svg.contains(r#"translate(50.000 40.000)"#));
        assert!(svg.contains(r#"width="150.000" height="60.000""#));
        assert!(svg.contains("Header") && svg.contains("Left") && svg.contains("Right"));
        assert!(!svg.contains("Covered"));
        assert!(Document::parse(&svg).is_ok());
    }

    #[test]
    fn resolves_the_saved_chart_cache_without_loading_formulas() {
        let body = r#"
          <p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="11" name="Chart"/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="0" y="0"/><a:ext cx="3810000" cy="1905000"/></p:xfrm>
          <a:graphic><a:graphicData><c:chart r:id="rIdChart"/></a:graphicData></a:graphic>
          </p:graphicFrame>"#;
        let chart = format!(
            r#"<c:chartSpace {XML_NS}><c:chart><c:plotArea>
          <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:ser>
          <c:tx><c:v>売上 &amp; Cost</c:v></c:tx>
          <c:cat><c:strLit><c:pt idx="0"><c:v>2025</c:v></c:pt><c:pt idx="2"><c:v>2027</c:v></c:pt></c:strLit></c:cat>
          <c:val><c:numRef><c:f>NEVER_RENDER_ExternalWorkbook!A1:A3</c:f><c:numCache>
            <c:pt idx="0"><c:v>-12.5</c:v></c:pt><c:pt idx="2"><c:v>45</c:v></c:pt>
          </c:numCache></c:numRef></c:val></c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let mut requests = 0;
        let svg = render_slide_layout_with_charts(&slide(body), 3_810_000, 1_905_000, |id| {
            assert_eq!(id, "rIdChart");
            requests += 1;
            Ok(Some(chart.clone()))
        })
        .unwrap();
        assert_eq!(requests, 1);
        assert!(svg.contains(r#"data-docredock-kind="chart""#));
        assert!(svg.contains(r#"data-point="0" data-value="-12.5""#));
        assert!(svg.contains(r#"data-point="2" data-value="45""#));
        assert!(!svg.contains(r#"data-point="1""#));
        assert!(svg.contains("売上 &amp; Cost – 2027: 45"));
        assert!(!svg.contains("NEVER_RENDER_ExternalWorkbook"));
        assert!(Document::parse(&svg).is_ok());
    }

    #[test]
    fn keeps_output_inert_and_rejects_dtd_or_hidden_slides() {
        let body = r#"
        <p:sp><p:nvSpPr><p:cNvPr id="1" name="&lt;script&gt;bad&lt;/script&gt;"/></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="95250" y="190500"/><a:ext cx="190500" cy="95250"/></a:xfrm></p:spPr>
          <p:txBody><a:p><a:r><a:rPr><a:hlinkClick r:id="rIdLink"/></a:rPr>
              <a:t>&lt;svg onload=&quot;run()&quot;&gt;</a:t></a:r></a:p></p:txBody>
        </p:sp>"#;
        let xml = slide(body);
        let svg = render_slide_layout(&xml, 3_810_000, 1_905_000).unwrap();
        assert!(
            svg.contains("&lt;script&gt;") && svg.contains("&lt;svg onload=&quot;run()&quot;&gt;")
        );
        assert!(!svg.contains("<script") && !svg.contains("href="));
        assert!(Document::parse(&svg).is_ok());
        assert!(render_slide_layout(
            &format!("<!DOCTYPE sld [<!ENTITY external SYSTEM 'file:///secret'>]>{xml}"),
            3_810_000,
            1_905_000,
        )
        .is_err());
        let hidden = xml.replace("<p:sld ", "<p:sld show=\"0\" ");
        assert!(render_slide_layout(&hidden, 3_810_000, 1_905_000).is_err());
    }

    #[test]
    fn applies_theme_overrides_role_maps_and_script_fonts() {
        let document = slide(
            r#"
        <p:sp><p:nvSpPr><p:cNvPr id="4" name="Theme probe"/></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm>
            <a:solidFill><a:schemeClr val="accent1"><a:shade val="50000"/></a:schemeClr></a:solidFill></p:spPr>
          <p:style><a:fontRef idx="major"><a:schemeClr val="tx1"/></a:fontRef></p:style>
          <p:txBody><a:p><a:r><a:rPr lang="ja-JP"><a:ea typeface="+mj-ea"/></a:rPr><a:t>日本語</a:t></a:r>
            <a:r><a:rPr><a:noFill/></a:rPr><a:t>HIDDEN-NO-FILL</a:t></a:r></a:p></p:txBody>
        </p:sp>"#,
        );
        let master = format!(
            r#"<p:sldMaster {XML_NS}><p:clrMap tx1="dk2" accent1="accent2"/></p:sldMaster>"#
        );
        let layout = format!(
            r#"<p:sldLayout {XML_NS}><p:clrMapOvr><a:overrideClrMapping tx1="accent1"/></p:clrMapOvr></p:sldLayout>"#
        );
        let theme = format!(
            r#"<a:theme {XML_NS}><a:themeElements>
          <a:clrScheme><a:accent1><a:srgbClr val="112233"/></a:accent1>
            <a:accent2><a:srgbClr val="00FF00"/></a:accent2></a:clrScheme>
          <a:fontScheme><a:majorFont><a:latin typeface="Test Latin"/>
            <a:ea typeface=""/><a:font script="Jpan" typeface="Test Japanese"/>
          </a:majorFont></a:fontScheme></a:themeElements></a:theme>"#
        );
        let override_xml = format!(
            r#"<a:themeOverride {XML_NS}><a:clrScheme>
          <a:accent1><a:srgbClr val="204060"/></a:accent1></a:clrScheme></a:themeOverride>"#
        );
        let svg = render_slide_layout_with_assets(
            &document,
            3_810_000,
            1_905_000,
            LayoutParts {
                slide_layout: Some(&layout),
                slide_master: Some(&master),
                theme: Some(&theme),
                theme_overrides: &[&override_xml],
            },
            |_| Ok(None),
        )
        .unwrap();
        assert!(
            svg.contains(r##"<rect width="100.000" height="50.000" rx="0.000" fill="#008000""##),
            "{svg}"
        );
        assert!(
            svg.contains(
                r##"fill="#204060" fill-opacity="1.000" font-family="Test Japanese">日本語"##
            ),
            "{svg}"
        );
        assert!(!svg.contains("HIDDEN-NO-FILL"));
    }

    #[test]
    fn renders_matrix_paints_and_local_line_overrides() {
        let xml = slide(r#"
          <p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm></p:spPr>
            <p:style><a:lnRef idx="1"><a:srgbClr val="804020"/></a:lnRef><a:fillRef idx="1"><a:srgbClr val="204060"><a:alpha val="50000"/></a:srgbClr></a:fillRef><a:effectRef idx="1"/></p:style></p:sp>
          <p:sp><p:spPr><a:xfrm><a:off x="952500" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm>
            <a:noFill/><a:ln w="38100"><a:solidFill><a:srgbClr val="EEDDCC"/></a:solidFill><a:prstDash val="solid"/></a:ln><a:effectLst/></p:spPr>
            <p:style><a:lnRef idx="1"><a:srgbClr val="804020"/></a:lnRef><a:fillRef idx="1"><a:srgbClr val="FF00DD"/></a:fillRef><a:effectRef idx="1"/></p:style></p:sp>
          <p:sp><p:spPr><a:xfrm><a:off x="1905000" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm><a:ln><a:noFill/></a:ln></p:spPr>
            <p:style><a:lnRef idx="1"><a:srgbClr val="804020"/></a:lnRef><a:fillRef idx="1000"><a:srgbClr val="FF00DD"/></a:fillRef></p:style></p:sp>"#)
          .replace("<p:spTree>", r#"<p:bg><p:bgRef idx="1001"><a:srgbClr val="120034"/></p:bgRef></p:bg><p:spTree>"#);
        let theme = format!(
            r#"<a:theme {XML_NS}><a:themeElements><a:fmtScheme name="Matrix">
            <a:fillStyleLst><a:solidFill><a:srgbClr val="DECADE"/></a:solidFill></a:fillStyleLst>
            <a:lnStyleLst><a:ln w="28575" cap="rnd"><a:solidFill><a:schemeClr val="phClr"><a:shade val="50000"/></a:schemeClr></a:solidFill><a:prstDash val="dash"/><a:round/></a:ln></a:lnStyleLst>
        </a:fmtScheme></a:themeElements></a:theme>"#
        );
        let override_xml = format!(
            r#"<a:themeOverride {XML_NS}><a:fmtScheme name="Override matrix">
            <a:fillStyleLst><a:gradFill><a:gsLst><a:gs pos="0"><a:schemeClr val="phClr"><a:alphaMod val="50000"/></a:schemeClr></a:gs><a:gs pos="100000"><a:schemeClr val="phClr"><a:shade val="50000"/></a:schemeClr></a:gs></a:gsLst><a:lin ang="0"/></a:gradFill></a:fillStyleLst>
            <a:lnStyleLst><a:ln w="28575" cap="rnd"><a:solidFill><a:schemeClr val="phClr"><a:shade val="50000"/></a:schemeClr></a:solidFill><a:prstDash val="dash"/><a:round/></a:ln></a:lnStyleLst>
            <a:effectStyleLst><a:effectStyle><a:effectLst><a:outerShdw blurRad="5000"><a:srgbClr val="000000"/></a:outerShdw></a:effectLst></a:effectStyle></a:effectStyleLst>
            <a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
        </a:fmtScheme></a:themeOverride>"#
        );
        let svg = render_slide_layout_with_assets(
            &xml,
            3_810_000,
            1_905_000,
            LayoutParts {
                slide_layout: None,
                slide_master: None,
                theme: Some(&theme),
                theme_overrides: &[&override_xml],
            },
            |_| Ok(None),
        )
        .unwrap();
        assert!(svg.contains(r##"fill="#120034""##), "{svg}");
        assert!(
            svg.contains(r##"stop-color="#204060" stop-opacity="0.250""##),
            "{svg}"
        );
        assert!(
            svg.contains(r##"stop-color="#102030" stop-opacity="0.500""##),
            "{svg}"
        );
        assert!(svg.contains(r##"stroke="#402010" stroke-opacity="1.000" stroke-width="3.000" stroke-dasharray="9.000 6.000" stroke-linecap="round" stroke-linejoin="round""##), "{svg}");
        assert!(svg.contains(r##"fill="none" stroke="#EEDDCC" stroke-opacity="1.000" stroke-width="4.000" stroke-linecap="round""##), "{svg}");
        assert!(svg.contains(r#"fill="none" stroke="none""#), "{svg}");
        assert_eq!(
            svg.matches("DrawingML effects and 3D styling are unsupported.")
                .count(),
            1
        );
        assert!(!svg.contains("DECADE") && !svg.contains("FF00DD"));
        assert!(Document::parse(&svg).is_ok());
    }

    #[test]
    fn draws_saved_shape_extrusion_and_bevels_with_affine_text_projection() {
        let xml = slide(
            r#"
          <p:sp><p:nvSpPr><p:cNvPr id="31" name="Extruded"/></p:nvSpPr><p:spPr>
            <a:xfrm><a:off x="952500" y="476250"/><a:ext cx="952500" cy="666750"/></a:xfrm>
            <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="336699"/></a:solidFill>
            <a:scene3d><a:camera prst="orthographicFront"><a:rot lat="-1800000" lon="1800000" rev="0"/></a:camera><a:lightRig rig="flat" dir="t"/></a:scene3d>
            <a:sp3d extrusionH="285750" prstMaterial="flat"><a:bevelT w="38100" h="38100" prst="angle"/><a:extrusionClr><a:srgbClr val="CC5511"/></a:extrusionClr></a:sp3d>
          </p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>Estimates</a:t></a:r></a:p></p:txBody></p:sp>
          <p:sp><p:nvSpPr><p:cNvPr id="32" name="Hidden" hidden="1"/></p:nvSpPr><p:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="666750"/></a:xfrm>
            <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="654321"/></a:solidFill>
            <a:scene3d><a:camera prst="isometricLeftUp"/><a:lightRig rig="flat" dir="t"/></a:scene3d>
            <a:sp3d extrusionH="285750"/>
          </p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>HIDDEN-3D-TEXT</a:t></a:r></a:p></p:txBody></p:sp>"#,
        );
        let svg = render_slide_layout(&xml, 3_810_000, 1_905_000).unwrap();
        let doc = Document::parse(&svg).unwrap();
        let only = |tag| {
            doc.descendants()
                .find(|node| node.attribute("data-drawingml-face") == Some(tag))
                .unwrap()
        };
        let front = only("front");
        assert_eq!(front.attribute("fill"), Some("#336699"));
        assert_ne!(
            front.attribute("d"),
            Some("M 0.000 0.000 L 100.000 0.000 L 100.000 70.000 L 0.000 70.000 Z")
        );
        assert_eq!(only("extrusion").attribute("fill"), Some("#CC5511"));
        assert_eq!(only("bevel-front").attribute("fill"), Some("#336699"));
        assert!(svg.contains("Estimates") && svg.contains("data-drawingml-depth-text"));
        assert!(!svg.contains("HIDDEN-3D-TEXT") && !svg.contains("data-shape-id=\"32\""));
        assert!(!svg.contains("DrawingML effects and 3D styling are unsupported."));
    }

    #[test]
    fn uses_theme_extrusion_colors_and_falls_back_for_unknown_materials() {
        let xml = slide(
            r#"
          <p:sp><p:spPr><a:xfrm><a:off x="476250" y="476250"/><a:ext cx="952500" cy="666750"/></a:xfrm>
            <a:prstGeom prst="ellipse"/><a:solidFill><a:srgbClr val="336699"/></a:solidFill></p:spPr>
            <p:style><a:effectRef idx="1"><a:srgbClr val="FFBB00"/></a:effectRef></p:style>
          </p:sp>"#,
        );
        let theme = format!(
            r#"<a:theme {XML_NS}><a:themeElements><a:fmtScheme name="Extruded">
          <a:effectStyleLst><a:effectStyle><a:effectLst/>
            <a:scene3d><a:camera prst="obliqueTopRight"/><a:lightRig rig="flat" dir="t"/></a:scene3d>
            <a:sp3d extrusionH="285750" prstMaterial="flat"><a:extrusionClr><a:schemeClr val="phClr"/></a:extrusionClr></a:sp3d>
          </a:effectStyle></a:effectStyleLst></a:fmtScheme></a:themeElements></a:theme>"#
        );
        let render = |theme: &str| {
            render_slide_layout_with_assets(
                &xml,
                3_810_000,
                1_905_000,
                LayoutParts {
                    slide_layout: None,
                    slide_master: None,
                    theme: Some(theme),
                    theme_overrides: &[],
                },
                |_| Ok(None),
            )
            .unwrap()
        };
        let svg = render(&theme);
        let doc = Document::parse(&svg).unwrap();
        assert!(doc
            .descendants()
            .any(
                |face| face.attribute("data-drawingml-face") == Some("extrusion")
                    && face.attribute("fill") == Some("#FFBB00")
            ));
        let svg = render(&theme.replace(
            r#"prstMaterial="flat""#,
            r#"prstMaterial="unknownMaterial""#,
        ));
        assert!(
            svg.contains("<ellipse")
                && svg.contains("DrawingML effects and 3D styling are unsupported.")
        );
        assert!(!svg.contains("data-drawingml-depth="));
    }

    #[test]
    fn renders_custom_polygon_material_and_its_saved_contour() {
        let shape = |material| {
            slide(&format!(
                r#"<p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="952500"/></a:xfrm>
                  <a:custGeom><a:pathLst><a:path w="100" h="100">
                    <a:moveTo><a:pt x="0" y="100"/></a:moveTo>
                    <a:lnTo><a:pt x="50" y="0"/></a:lnTo>
                    <a:lnTo><a:pt x="100" y="100"/></a:lnTo><a:close/>
                  </a:path></a:pathLst></a:custGeom>
                  <a:solidFill><a:srgbClr val="336699"/></a:solidFill>
                  <a:scene3d><a:camera prst="isometricLeftUp"/><a:lightRig rig="soft" dir="t"/></a:scene3d>
                  <a:sp3d extrusionH="190500" contourW="19050" prstMaterial="{material}">
                    <a:contourClr><a:srgbClr val="AABBCC"/></a:contourClr>
                  </a:sp3d>
                </p:spPr></p:sp>"#
            ))
        };
        let read = |material| render_slide_layout(&shape(material), 952500, 952500).unwrap();
        let metal = read("metal");
        let clear = read("clear");
        let wire = read("legacyWireframe");
        let first = |svg, attribute| {
            let doc = Document::parse(svg).unwrap();
            let value = doc
                .descendants()
                .find(|node| node.attribute("data-drawingml-face") == Some("front"))
                .and_then(|node| node.attribute(attribute))
                .map(str::to_owned);
            value
        };
        assert!(metal.contains(r#"data-drawingml-material="metal""#));
        assert!(metal.contains(r#"data-drawingml-face="extrusion""#));
        let path = first(&metal, "d").unwrap();
        assert_eq!(path.matches('L').count(), 2);
        assert_eq!(first(&metal, "stroke").as_deref(), Some("#AABBCC"));
        assert_eq!(first(&metal, "stroke-width").as_deref(), Some("2.000"));
        assert!(clear.contains(r#"data-drawingml-face="back""#));
        assert!(
            first(&clear, "fill-opacity")
                .unwrap()
                .parse::<f64>()
                .unwrap()
                < 1.0
        );
        assert_eq!(first(&wire, "fill").as_deref(), Some("none"));
    }

    #[test]
    fn embeds_bounded_raster_images_with_source_crop_and_ignores_linked_or_hidden_images() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, Rgba, RgbaImage};
        let hidden_crop_pixel = Rgba([250, 0, 0, 255]);
        let hidden_alpha_pixel = Rgba([99, 43, 1, 0]);
        let pixels = RgbaImage::from_fn(4, 2, |x, y| match (x, y) {
            (0 | 3, _) => hidden_crop_pixel,
            (2, 0) => hidden_alpha_pixel,
            _ => Rgba([0, 34, 89, 255]),
        });
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(pixels.as_raw(), 4, 2, ExtendedColorType::Rgba8)
            .unwrap();
        let mut text_chunk = b"tEXtNote\0PRIVATE-ZIP-PICTURE-METADATA".to_vec();
        let crc = text_chunk.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xedb88320 * (crc & 1))
            })
        });
        text_chunk.extend_from_slice(&(!crc).to_be_bytes());
        text_chunk.splice(
            0..0,
            (b"Note\0PRIVATE-ZIP-PICTURE-METADATA".len() as u32).to_be_bytes(),
        );
        png.splice(png.len() - 12..png.len() - 12, text_chunk);
        let picture = |id, attributes: &str, hidden| {
            format!(
                r#"
          <p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Picture" hidden="{hidden}"/></p:nvPicPr>
            <p:blipFill><a:blip {attributes}/><a:srcRect l="25000" r="25%"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>
            <p:spPr><a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm>
              <a:prstGeom prst="ellipse"/></p:spPr>
          </p:pic>"#
            )
        };
        let invisible = picture(5, r#"r:embed="rInvisible""#, 0).replace(
            r#"<a:blip r:embed="rInvisible"/>"#,
            r#"<a:blip r:embed="rInvisible"><a:alphaModFix amt="0"/></a:blip>"#,
        );
        let document = slide(&format!(
            "{}{}{}{}{invisible}",
            picture(1, r#"r:embed="rPng""#, 0),
            picture(2, r#"r:link="rExternal""#, 0),
            picture(3, r#"r:embed="rHidden""#, 1),
            picture(4, r#"r:embed="rActive""#, 0)
        ));
        let mut requested = Vec::new();
        let svg = render_slide_layout_with_assets(
            &document,
            3_810_000,
            1_905_000,
            LayoutParts {
                slide_layout: None,
                slide_master: None,
                theme: None,
                theme_overrides: &[],
            },
            |asset| {
                let AssetRequest::Picture {
                    relationship,
                    owner: None,
                } = asset
                else {
                    panic!("unexpected request");
                };
                requested.push(relationship.to_owned());
                let bytes = if relationship == "rPng" {
                    png.clone()
                } else {
                    b"<svg onload='alert(1)'/>".to_vec()
                };
                Ok(Some(Asset::Picture(bytes)))
            },
        )
        .unwrap();
        assert_eq!(requested, ["rPng", "rActive"]);
        assert!(
            svg.contains(r#"matrix(0.000000 1.000000 -1.000000 0.000000"#),
            "{svg}"
        );
        assert!(svg.contains("<clipPath") && svg.contains("data:image/png;base64,"));
        assert!(!svg.contains("alert") && !svg.contains("data:image/svg+xml"));
        assert!(!svg.contains(r#"data-shape-id="5""#));
        let encoded = svg
            .split_once("data:image/png;base64,")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        let fitted = STANDARD.decode(encoded).unwrap();
        assert!(!fitted
            .windows(b"PRIVATE-ZIP-PICTURE-METADATA".len())
            .any(|bytes| bytes == b"PRIVATE-ZIP-PICTURE-METADATA"));
        let fitted = image::load_from_memory(&fitted).unwrap().into_rgba8();
        assert_eq!(fitted.dimensions(), (2, 2));
        assert!(fitted.pixels().all(|pixel| *pixel != hidden_crop_pixel));
        assert_eq!(*fitted.get_pixel(1, 0), Rgba([0, 0, 0, 0]));
        assert!(Document::parse(&svg).is_ok());
    }

    #[test]
    fn resolves_only_the_named_local_smartart_cache_and_draws_its_shapes() {
        use std::io::Write as _;
        const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
        const DGM: &str = "http://schemas.openxmlformats.org/drawingml/2006/diagram";
        let slide_xml = slide(&format!(
            r#"
        <p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="1" name="SmartArt"/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="952500" y="476250"/><a:ext cx="1905000" cy="952500"/></p:xfrm>
          <a:graphic><a:graphicData><dgm:relIds xmlns:dgm="{DGM}" r:dm="rData"/></a:graphicData></a:graphic>
        </p:graphicFrame>"#
        ));
        let data = format!(
            r#"<dgm:dataModel xmlns:dgm="{DGM}" xmlns:dsp="{DIAGRAM_DRAWING_NS}"><dgm:extLst><dgm:ext><dsp:dataModelExt relId="rSaved"/></dgm:ext></dgm:extLst></dgm:dataModel>"#
        );
        let cache = format!(
            r#"<dsp:drawing {XML_NS} xmlns:dsp="{DIAGRAM_DRAWING_NS}">
          <dsp:spTree><dsp:sp><dsp:nvSpPr><dsp:cNvPr id="5" name="Item"/></dsp:nvSpPr>
            <dsp:spPr><a:xfrm><a:off x="476250" y="190500"/><a:ext cx="952500" cy="476250"/></a:xfrm>
              <a:solidFill><a:srgbClr val="FF5500"/></a:solidFill></dsp:spPr>
            <dsp:txBody><a:p><a:r><a:t>保存図形</a:t></a:r></a:p></dsp:txBody></dsp:sp>
            <dsp:sp><dsp:nvSpPr><dsp:cNvPr id="6" hidden="1" name="hidden cache record"/></dsp:nvSpPr>
              <dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="476250"/></a:xfrm></dsp:spPr>
              <dsp:txBody><a:p><a:r><a:t>HIDDEN-CACHE</a:t></a:r></a:p></dsp:txBody></dsp:sp>
            <dsp:graphicFrame><dsp:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="476250"/></dsp:xfrm>
              <a:graphic><a:graphicData><dgm:relIds xmlns:dgm="{DGM}" r:dm="rData"/></a:graphicData></a:graphic>
            </dsp:graphicFrame>
          </dsp:spTree></dsp:drawing>"#
        );
        let make_package = |draw_target: &str, extra: &str| {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let reltype = "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing";
            for (name, contents) in [
                (
                    "ppt/presentation.xml",
                    format!(
                        r#"<p:presentation {XML_NS}><p:sldIdLst><p:sldId r:id="rSlide"/></p:sldIdLst><p:sldSz cx="3810000" cy="1905000"/></p:presentation>"#
                    ),
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    format!(
                        r#"<Relationships xmlns="{PKG}"><Relationship Id="rSlide" Target="slides/slide1.xml" Type="{REL}/slide"/></Relationships>"#
                    ),
                ),
                ("ppt/slides/slide1.xml", slide_xml.clone()),
                (
                    "ppt/slides/_rels/slide1.xml.rels",
                    format!(
                        r#"<Relationships xmlns="{PKG}"><Relationship Id="rData" Target="../diagrams/data1.xml" Type="{REL}/diagramData"/></Relationships>"#
                    ),
                ),
                ("ppt/diagrams/data1.xml", data.clone()),
                (
                    "ppt/diagrams/_rels/data1.xml.rels",
                    format!(
                        r#"<Relationships xmlns="{PKG}"><Relationship Id="rOther" Target="missing.xml" Type="{reltype}"/><Relationship Id="rSaved" Target="{draw_target}" Type="{reltype}" {extra}/></Relationships>"#
                    ),
                ),
                ("ppt/diagrams/drawing1.xml", cache.clone()),
            ] {
                writer
                    .start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(contents.as_bytes()).unwrap();
            }
            zip::ZipArchive::new(writer.finish().unwrap()).unwrap()
        };
        let mut pages = crate::office::slide_layouts(make_package("drawing1.xml", "")).unwrap();
        let svg = pages.remove(0).svg;
        assert!(svg.contains(r#"data-docredock-kind="smartart""#));
        assert!(
            svg.contains(r#"viewBox="50.000 20.000 100.000 50.000""#),
            "{svg}"
        );
        assert!(svg.contains("保存図形") && svg.contains("FF5500"));
        assert!(!svg.contains("HIDDEN-CACHE"));
        assert_eq!(svg.matches(r#"data-docredock-kind="smartart""#).count(), 1);
        assert!(svg.contains("A cached SmartArt shape tree cannot contain additional graphics."));
        let mut pages = crate::office::slide_layouts(make_package(
            "https://example.invalid/diagram.xml",
            r#"TargetMode="External""#,
        ))
        .unwrap();
        let svg = pages.remove(0).svg;
        assert!(svg.contains("SmartArt has no usable saved drawing."));
        assert!(!svg.contains("example.invalid") && !svg.contains("保存図形"));
    }

    #[test]
    fn complex_presentation_embeds_its_real_picture_parts_through_the_package_reader() {
        let package: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/DocRedock.Tests/Fixtures/Pptx/complex-design-doc.pptx"
        ));
        let archive = zip::ZipArchive::new(Cursor::new(package)).unwrap();
        let slides = crate::office::slide_layouts(archive).unwrap();
        assert!(slides
            .iter()
            .any(|slide| slide.svg.contains("data:image/png;base64,")));
        assert!(slides
            .iter()
            .any(|slide| slide.svg.contains("SmartArt has no usable saved drawing.")));
    }

    #[test]
    fn reconstructs_basic_process_from_its_named_package_parts() {
        use std::io::Write as _;
        let fixture: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/DocRedock.Tests/Fixtures/Pptx/complex-design-doc.pptx"
        ));
        let definition = r#"<dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/process1#1">
          <dgm:sampData><dgm:dataModel><dgm:ptLst><dgm:pt modelId="SAMPLE"><dgm:prSet phldrT="SAMPLE-ONLY"/></dgm:pt></dgm:ptLst></dgm:dataModel></dgm:sampData>
          <dgm:layoutNode name="root"><dgm:varLst><dgm:dir/></dgm:varLst>
            <dgm:choose><dgm:if func="var" arg="dir" op="equ" val="norm"><dgm:alg type="lin"/></dgm:if>
              <dgm:else><dgm:alg type="lin"><dgm:param type="linDir" val="fromR"/></dgm:alg></dgm:else></dgm:choose>
            <dgm:forEach axis="ch" ptType="node"><dgm:layoutNode name="node">
              <dgm:alg type="tx"/><dgm:shape type="roundRect"/><dgm:presOf axis="desOrSelf" ptType="node"/>
            </dgm:layoutNode></dgm:forEach>
          </dgm:layoutNode></dgm:layoutDef>"#;
        let render = |definition: &str, cyclic: bool| {
            let mut fixture = zip::ZipArchive::new(Cursor::new(fixture)).unwrap();
            let mut result = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for index in 0..fixture.len() {
                let mut entry = fixture.by_index(index).unwrap();
                if entry.is_dir() {
                    continue;
                }
                let name = entry.name().unwrap().into_owned();
                result
                    .start_file(&name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                match name.as_str() {
                    "ppt/diagrams/layout1.xml" => result.write_all(definition.as_bytes()).unwrap(),
                    "ppt/diagrams/data1.xml" => {
                        let mut data = String::new();
                        std::io::Read::read_to_string(&mut entry, &mut data).unwrap();
                        let data = data.replace(r#"dirty="0"/><a:t>部長承認("#, r#"dirty="0"><a:noFill/></a:rPr><a:t>HIDDEN-RUN["#)
                            .replace("</dgm:ptLst>", r#"<dgm:pt modelId="unconnected"><dgm:t><a:p><a:r><a:t>HIDDEN-UNCONNECTED</a:t></a:r></a:p></dgm:t></dgm:pt></dgm:ptLst>"#);
                        let data = if cyclic {
                            data.replace("</dgm:cxnLst>", r#"<dgm:cxn srcId="{B0000000-0000-0000-0000-000000000000}" destId="{A0000000-0000-0000-0000-000000000000}" modelId="cycle" type="parOf" srcOrd="0" destOrd="0"/></dgm:cxnLst>"#)
                        } else {
                            data
                        };
                        result.write_all(data.as_bytes()).unwrap();
                    }
                    _ => {
                        std::io::copy(&mut entry, &mut result).unwrap();
                    }
                }
            }
            let package = zip::ZipArchive::new(result.finish().unwrap()).unwrap();
            crate::office::slide_layouts(package)
                .unwrap()
                .into_iter()
                .map(|slide| slide.svg)
                .collect::<String>()
        };
        let svg = render(definition, false);
        let inferred = r#"<svg data-docredock-kind="smartart" data-docredock-status="inferred""#;
        let (_, diagram) = svg.split_once(inferred).unwrap();
        let (diagram, _) = diagram.split_once("</svg>").unwrap();
        assert!(diagram.find("申請受付").unwrap() < diagram.find("支払確定").unwrap());
        assert!(diagram.contains("Inferred SmartArt"));
        assert!(
            !svg.contains("SAMPLE-ONLY")
                && !svg.contains("HIDDEN-UNCONNECTED")
                && !svg.contains("HIDDEN-RUN")
        );
        let cyclic = render(definition, true);
        assert!(cyclic.contains("Its source layout or data is unsupported."));
        assert!(!cyclic.contains(inferred));
        let custom = render(&definition.replace("process1#1", "custom"), false);
        assert!(custom.contains("Its source layout or data is unsupported."));
        assert!(!custom.contains(inferred));
    }

    #[test]
    fn renders_actual_presentation_geometry_and_japanese_text() {
        let package: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/DocRedock.Tests/Fixtures/Pptx/schedule-shape-grid-gapped.pptx"
        ));
        let mut zip = zip::ZipArchive::new(Cursor::new(package)).unwrap();
        let part = read_part(&mut zip, "ppt/slides/slide1.xml");
        let svg = render_slide_layout(&part, 12_191_695, 6_858_000).unwrap();
        let doc = Document::parse(&svg).unwrap();
        assert_eq!(
            doc.descendants()
                .filter(|node| node.attribute("data-shape-id").is_some())
                .count(),
            25
        );
        assert!(svg.contains("9/1"));
        assert!(svg.contains("設計"));
        let layout = read_part(&mut zip, "ppt/slideLayouts/slideLayout6.xml");
        let master = read_part(&mut zip, "ppt/slideMasters/slideMaster1.xml");
        let svg = render_slide_layout_with_parts(
            &part,
            12_191_695,
            6_858_000,
            Some(&layout),
            Some(&master),
            |_| Ok(None),
        )
        .unwrap();
        let parsed = Document::parse(&svg).unwrap();
        let title = parsed
            .descendants()
            .find(|node| node.attribute("data-shape-id") == Some("2"))
            .unwrap();
        assert_eq!(
            title.attribute("transform"),
            Some("matrix(1.000000 0.000000 0.000000 1.000000 48.000 28.833)")
        );
        assert!(svg.contains("隙間のある図形格子"));
        assert!(!svg.contains("Object position is unavailable"));
        assert!(!svg.contains("Click to edit Master title style"));
    }

    #[test]
    fn renders_columns_and_pie_data_from_actual_powerpoint_chart_parts() {
        let package: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/DocRedock.Tests/Fixtures/Pptx/complex-design-doc.pptx"
        ));
        let mut zip = zip::ZipArchive::new(Cursor::new(package)).unwrap();
        let slide = read_part(&mut zip, "ppt/slides/slide8.xml");
        let svg = render_slide_layout_with_charts(&slide, 12_191_695, 6_858_000, |id| {
            let path = match id {
                "rId2" => "ppt/charts/chart1.xml",
                "rId3" => "ppt/charts/chart2.xml",
                _ => return Ok(None),
            };
            Ok(Some(read_part(&mut zip, path)))
        })
        .unwrap();
        assert_eq!(svg.matches(r#"data-docredock-kind="chart""#).count(), 2);
        assert!(svg.contains(r#"data-point="2" data-value="9""#));
        assert!(svg.contains(r#"data-point="0" data-value="58""#));
        assert!(Document::parse(&svg).is_ok());
    }

    fn read_part(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> String {
        let mut part = String::new();
        zip.by_name(name)
            .unwrap()
            .read_to_string(&mut part)
            .unwrap();
        part
    }
}
