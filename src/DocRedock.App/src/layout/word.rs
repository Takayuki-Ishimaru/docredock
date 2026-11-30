use std::{collections::HashMap, fmt::Write};

use super::{
    child, drawing, escaped, is_on, scene_child, text, Asset, AssetRequest, Frame, Layout, Matrix,
    Paint, PlaceholderFrames, StyleMatrix, Theme, Xml, DRAWING_NS, EMU_PER_PX, MAX_EMU,
    MAX_OBJECTS, MAX_SVG_BYTES,
};
use crate::model::BoxError;

pub(crate) const SHAPE_NS: &str =
    "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
pub(crate) const CANVAS_NS: &str =
    "http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas";

pub(crate) type WordShapeRun = (bool, bool, bool, Option<String>, Option<u32>);

pub(super) fn shape_svg(
    data: Xml<'_, '_>,
    width_emu: u32,
    height_emu: u32,
    runs: &HashMap<roxmltree::NodeId, WordShapeRun>,
    resolve: &mut dyn FnMut(&str) -> Result<Option<Vec<u8>>, BoxError>,
) -> Result<Option<String>, BoxError> {
    let width = f64::from(width_emu) / EMU_PER_PX;
    let height = f64::from(height_emu) / EMU_PER_PX;
    let default_frame = Frame {
        width,
        height,
        matrix: Matrix::IDENTITY,
    };
    let (canvas, shapes) = match data.attribute("uri") {
        Some(SHAPE_NS) => (
            None,
            child(data, &[SHAPE_NS], "wsp")
                .into_iter()
                .collect::<Vec<_>>(),
        ),
        Some(CANVAS_NS) => {
            let Some(canvas) = child(data, &[CANVAS_NS], "wpc") else {
                return Ok(None);
            };
            (
                Some(canvas),
                canvas
                    .children()
                    .filter(|node| super::is_element(*node, &[SHAPE_NS], "wsp"))
                    .take(MAX_OBJECTS + 1)
                    .collect(),
            )
        }
        _ => return Ok(None),
    };
    if shapes.is_empty() || shapes.len() > MAX_OBJECTS {
        return Ok(None);
    }
    let mut asset = |request: AssetRequest<'_>| match request {
        AssetRequest::Picture { relationship, .. } => {
            resolve(relationship).map(|bytes| bytes.map(Asset::Picture))
        }
        _ => Ok(None),
    };
    let (view_width, view_height) = (width.max(1.0), height.max(1.0));
    let mut layout = Layout {
        out: format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{view_width:.6}" height="{view_height:.6}" viewBox="0 0 {view_width:.6} {view_height:.6}">"#
        ),
        asset: &mut asset,
        objects: 0,
        next_definition: 0,
        placeholders: PlaceholderFrames {
            layout: Vec::new(),
            master: Vec::new(),
        },
        theme: Theme::default(),
        matrix: StyleMatrix::default(),
    };
    if let Some(background) = canvas.and_then(|canvas| scene_child(canvas, "bg")) {
        let paint = layout.fill(Some(background), Paint::None)?;
        write!(
            layout.out,
            r#"<rect width="{width:.3}" height="{height:.3}" {} />"#,
            paint.attributes("fill")
        )?;
    }
    for shape in shapes {
        crate::cancellation::checkpoint()?;
        if ["cNvPr", "cNvSpPr"].iter().any(|name| {
            scene_child(shape, name).is_some_and(|props| is_on(props.attribute("hidden")))
        }) {
            continue;
        }
        let props = scene_child(shape, "spPr");
        let frame = props
            .and_then(|props| drawing(props, "xfrm"))
            .map(|transform| Frame::resolve(transform, Matrix::IDENTITY))
            .transpose()?
            .unwrap_or(default_frame);
        layout.out.push_str("<g");
        frame.matrix.attribute(&mut layout.out)?;
        layout.out.push('>');
        let textbox = scene_child(shape, "txbx");
        let has_separate_text = textbox.is_some_and(|textbox| {
            textbox.descendants().any(|node| {
                super::is_element(node, crate::word_layout::W_NS, "t")
                    && node.text().is_some_and(|value| !value.is_empty())
                    && node
                        .parent_element()
                        .is_some_and(|run| runs.contains_key(&run.id()))
            })
        });
        layout.shape(
            shape,
            props,
            frame,
            &Paint::None,
            false,
            None,
            has_separate_text,
        )?;
        if let Some(textbox) = textbox {
            let properties = scene_child(shape, "bodyPr");
            let insets = ["lIns", "tIns", "rIns", "bIns"].map(|attribute| {
                properties
                    .and_then(|node| node.attribute(attribute))
                    .and_then(|value| value.parse::<i64>().ok())
                    .filter(|value| (0..=MAX_EMU).contains(value))
            });
            let anchor = properties.and_then(|node| node.attribute("anchor"));
            render_textbox(
                &mut layout.out,
                textbox,
                (frame.width, frame.height),
                insets,
                anchor,
                runs,
                &layout.theme,
            )?;
        }
        layout.out.push_str("</g>");
        if layout.out.len() > MAX_SVG_BYTES {
            return Err("Rendered Word drawing exceeds 16 MiB.".into());
        }
    }
    layout.out.push_str("</svg>");
    Ok(Some(layout.out))
}

fn render_textbox(
    out: &mut String,
    textbox: Xml<'_, '_>,
    (width, height): (f64, f64),
    insets: [Option<i64>; 4],
    anchor: Option<&str>,
    runs: &HashMap<roxmltree::NodeId, WordShapeRun>,
    theme: &Theme,
) -> Result<(), BoxError> {
    let mut body = format!(r#"<a:txBody xmlns:a="{}"><a:bodyPr"#, DRAWING_NS[0]);
    for (attr, inset) in ["lIns", "tIns", "rIns", "bIns"].into_iter().zip(insets) {
        if let Some(value) = inset {
            write!(body, " {attr}=\"{value}\"")?;
        }
    }
    if let Some(value @ ("t" | "ctr" | "b")) = anchor {
        write!(body, " anchor=\"{value}\"")?;
    }
    body.push_str("/>");
    for paragraph in textbox
        .descendants()
        .filter(|&node| super::is_element(node, crate::word_layout::W_NS, "p"))
    {
        let align = child(paragraph, crate::word_layout::W_NS, "pPr")
            .and_then(|props| child(props, crate::word_layout::W_NS, "jc"))
            .and_then(|align| crate::word_layout::wattr(align, "val"));
        let align = match align.as_deref() {
            Some("center") => "ctr",
            Some("right" | "end") => "r",
            _ => "l",
        };
        let mut visible = false;
        for run in paragraph
            .descendants()
            .filter(|&node| super::is_element(node, crate::word_layout::W_NS, "r"))
        {
            if run
                .ancestors()
                .skip(1)
                .find(|&node| super::is_element(node, crate::word_layout::W_NS, "p"))
                != Some(paragraph)
            {
                continue;
            }
            let Some((bold, italic, underline, color, size)) = runs.get(&run.id()) else {
                continue;
            };
            if !visible {
                write!(body, r#"<a:p><a:pPr algn="{align}"/>"#)?;
                visible = true;
            }
            for node in run.children() {
                if super::is_element(node, crate::word_layout::W_NS, "br") {
                    body.push_str("<a:br/>");
                    continue;
                }
                let value = if super::is_element(node, crate::word_layout::W_NS, "t") {
                    node.text()
                } else if super::is_element(node, crate::word_layout::W_NS, "tab") {
                    Some("\t")
                } else {
                    None
                };
                let Some(value) = value else {
                    continue;
                };
                let size = size.unwrap_or(240) * 5;
                let (bold, italic) = (u8::from(*bold), u8::from(*italic));
                let underline = if *underline { "sng" } else { "none" };
                write!(
                    body,
                    r#"<a:r><a:rPr sz="{size}" b="{bold}" i="{italic}" u="{underline}">"#
                )?;
                if let Some(rgb) = color.as_deref().and_then(|value| value.strip_prefix('#')) {
                    write!(
                        body,
                        r#"<a:solidFill><a:srgbClr val="{rgb}"/></a:solidFill>"#
                    )?;
                }
                body.push_str("</a:rPr><a:t>");
                escaped(&mut body, value);
                body.push_str("</a:t></a:r>");
            }
        }
        if visible {
            body.push_str("</a:p>");
        }
    }
    body.push_str("</a:txBody>");
    let document = super::parse_xml(&body)?;
    text::render(
        out,
        document.root_element(),
        width,
        height,
        theme,
        false,
        None,
    )
}

pub(crate) fn legacy_word_textbox(
    out: &mut String,
    textbox: Xml<'_, '_>,
    size: (f64, f64),
    insets: [i64; 4],
    anchor: Option<&str>,
    runs: &HashMap<roxmltree::NodeId, WordShapeRun>,
) -> Result<(), BoxError> {
    render_textbox(
        out,
        textbox,
        size,
        insets.map(Some),
        anchor,
        runs,
        &Theme::default(),
    )
}

pub(crate) fn legacy_word_picture(
    out: &mut String,
    bytes: &[u8],
    (width, height): (f64, f64),
    [left, top, right, bottom]: [u32; 4],
) -> Result<bool, BoxError> {
    // Use the same bounded crop, masked-pixel removal and PNG encoder as DrawingML.
    let fill = format!(
        r#"<a:blipFill xmlns:a="{}"><a:blip/><a:srcRect l="{left}" t="{top}" r="{right}" b="{bottom}"/></a:blipFill>"#,
        DRAWING_NS[0]
    );
    let doc = super::parse_xml(&fill)?;
    let state = super::assets::write_picture(
        out,
        bytes,
        doc.root_element(),
        Frame {
            width,
            height,
            matrix: Matrix::IDENTITY,
        },
        super::assets::PictureMask::Rectangle,
    )?;
    Ok(!matches!(state, super::assets::PictureState::Unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn populated_word_textbox_uses_marked_flat_fallback_in_rear_camera() {
        let shape = |hidden: bool, color: &str, textbox: &str| {
            let hidden = if hidden {
                r#"<wps:cNvSpPr hidden="1"/>"#
            } else {
                ""
            };
            format!(
                r#"<wps:wsp>{hidden}<wps:spPr><a:prstGeom prst="rect"/>
              <a:solidFill><a:srgbClr val="{color}"/></a:solidFill>
              <a:scene3d><a:camera prst="orthographicFront"><a:rot lat="0" lon="10800000" rev="0"/></a:camera>
                <a:lightRig rig="flat" dir="t"/></a:scene3d>
              <a:sp3d extrusionH="95250" prstMaterial="flat"/>
            </wps:spPr>{textbox}</wps:wsp>"#
            )
        };
        let text_box = |value| {
            format!(
                r#"<wps:txbx><w:txbxContent><w:p><w:r><w:t/><w:t>{value}</w:t></w:r>
            </w:p></w:txbxContent></wps:txbx>"#
            )
        };
        let content = format!(
            r#"<a:graphicData xmlns:a="{}" xmlns:wps="{SHAPE_NS}" xmlns:wpc="{CANVAS_NS}"
            xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" uri="{CANVAS_NS}"><wpc:wpc>
          {}{}{}</wpc:wpc></a:graphicData>"#,
            DRAWING_NS[0],
            shape(false, "224466", &text_box("Word textbox")),
            shape(false, "884422", ""),
            shape(true, "FEDCBA", &text_box("HIDDEN_BOX"))
        );
        let doc = super::super::parse_xml(&content).unwrap();
        let runs = doc
            .descendants()
            .filter(|node| node.has_tag_name("r"))
            .map(|node| (node.id(), (false, false, false, None, None)))
            .collect();
        let svg = shape_svg(doc.root_element(), 1_905_000, 952_500, &runs, &mut |_| {
            Ok(None)
        })
        .unwrap()
        .unwrap();
        assert!(svg.contains("Word textbox"));
        assert!(svg.contains("#224466") && svg.contains(r#"data-docredock-status="unsupported""#));
        assert_eq!(svg.matches("data-drawingml-depth=").count(), 1);
        assert!(!svg.contains("HIDDEN_BOX") && !svg.contains("#FEDCBA"));
    }
}
