use super::{LineExclusion, ParagraphMeasure, Renderer, Xml, MAX_OUTPUT, WORD_DRAWING_NS, WP14_NS};
use crate::model::BoxError;
use base64::{engine::general_purpose::STANDARD, Engine};

const COORDINATE_LIMIT: i64 = 2_000_000_000;

fn child<'a>(node: Xml<'a>, name: &str) -> Option<Xml<'a>> {
    node.children().find(|node| {
        node.tag_name()
            .namespace()
            .is_some_and(|ns| WORD_DRAWING_NS.contains(&ns))
            && node.has_tag_name(name)
    })
}

fn emu(value: &str) -> Option<i64> {
    let value = value.trim().parse().ok()?;
    (-COORDINATE_LIMIT..=COORDINATE_LIMIT)
        .contains(&value)
        .then_some(value)
}

fn points(value: i64) -> f64 {
    value as f64 / 12_700.0
}

enum Offset {
    Emu(i64),
    Align(f64),
    Inside,
    Outside,
    Fraction(f64),
}

struct Axis<'a> {
    reference: &'a str,
    offset: Offset,
}

impl<'a> Axis<'a> {
    fn read(node: Xml<'a>) -> Option<Self> {
        let reference = node.attribute("relativeFrom")?;
        let offset = if let Some(align) = child(node, "align") {
            match align.text()?.trim() {
                "left" | "top" => Offset::Align(0.0),
                "center" => Offset::Align(0.5),
                "right" | "bottom" => Offset::Align(1.0),
                "inside" => Offset::Inside,
                "outside" => Offset::Outside,
                _ => return None,
            }
        } else if let Some(position) = child(node, "posOffset") {
            Offset::Emu(emu(position.text()?)?)
        } else {
            let name = if node.has_tag_name("positionH") {
                "pctPosHOffset"
            } else {
                "pctPosVOffset"
            };
            let value = node
                .children()
                .find(|child| child.has_tag_name((WP14_NS, name)))?
                .text()?
                .trim();
            let fraction = if let Some(percent) = value.strip_suffix('%') {
                percent.parse::<f64>().ok()? / 100.0
            } else {
                f64::from(value.parse::<i32>().ok()?) / 100_000.0
            };
            if !(-100.0..=100.0).contains(&fraction) {
                return None;
            }
            Offset::Fraction(fraction)
        };
        Some(Self { reference, offset })
    }

    fn point_offset(&self, size: f64, extent: f64) -> Option<f64> {
        match self.offset {
            Offset::Emu(value) => Some(points(value)),
            Offset::Align(factor) => Some((size - extent) * factor),
            Offset::Fraction(factor) => Some(size * factor),
            Offset::Inside | Offset::Outside => None,
        }
    }

    fn coordinate(&self, origin: &str, size: &str, extent: f64) -> String {
        let offset = match self.offset {
            Offset::Emu(value) => format!("{:.6}pt", points(value)),
            Offset::Align(factor) => format!("({size} - {extent:.6}pt) * {factor}"),
            Offset::Inside => format!("({size} - {extent:.6}pt) * var(--wl-inside)"),
            Offset::Outside => format!("({size} - {extent:.6}pt) * var(--wl-outside)"),
            Offset::Fraction(factor) => format!("({size}) * {factor:.6}"),
        };
        format!("calc({origin} + {offset})")
    }
}

pub(super) struct Anchor<'a> {
    horizontal: Axis<'a>,
    vertical: Axis<'a>,
    behind_text: bool,
    z_order: i64,
    in_cell: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Wrap<'a> {
    pub(super) top_and_bottom: bool,
    pub(super) side: Option<&'a str>,
    pub(super) distances: [f64; 4],
    pub(super) contour: Option<Xml<'a>>,
}

struct WrapReservation {
    markup: String,
    block_height: u32,
    exclusion: Option<LineExclusion>,
}

impl<'a> Wrap<'a> {
    fn read(frame: Xml<'a>) -> Option<Self> {
        let (wrap, top_and_bottom) = ["wrapTopAndBottom", "wrapSquare", "wrapTight", "wrapThrough"]
            .into_iter()
            .find_map(|name| child(frame, name).map(|node| (node, name == "wrapTopAndBottom")))?;
        let distances = ["distL", "distT", "distR", "distB"].map(|attribute| {
            wrap.attribute(attribute)
                .or_else(|| frame.attribute(attribute))
                .and_then(emu)
                .map_or(0.0, |value| points(value.max(0)))
        });
        Some(Self {
            top_and_bottom,
            side: wrap.attribute("wrapText"),
            distances,
            contour: child(wrap, "wrapPolygon"),
        })
    }
}

impl<'a> Anchor<'a> {
    pub(super) fn legacy(
        x: (&'a str, Option<f64>, f64),
        y: (&'a str, Option<f64>, f64),
        z_order: i32,
        in_cell: bool,
    ) -> Self {
        let axis = |(reference, align, points): (&'a str, Option<f64>, f64)| Axis {
            reference,
            offset: align
                .map(Offset::Align)
                .unwrap_or(Offset::Emu((points * 12_700.0).round() as i64)),
        };
        Self {
            horizontal: axis(x),
            vertical: axis(y),
            behind_text: z_order < 0,
            z_order: i64::from(z_order),
            in_cell,
        }
    }

    fn read(frame: Xml<'a>) -> Option<Self> {
        let on = |name| matches!(frame.attribute(name), Some("true" | "1" | "on"));
        let (horizontal, vertical) = if on("simplePos") {
            let position = child(frame, "simplePos")?;
            let from_offset = |name| {
                Some(Axis {
                    reference: "page",
                    offset: Offset::Emu(emu(position.attribute(name)?)?),
                })
            };
            (from_offset("x")?, from_offset("y")?)
        } else {
            (
                Axis::read(child(frame, "positionH")?)?,
                Axis::read(child(frame, "positionV")?)?,
            )
        };
        let behind_text = on("behindDoc");
        let z_order = frame
            .attribute("relativeHeight")
            .and_then(|value| value.parse::<u32>().ok())
            .map_or(1, |value| {
                i64::from(value).clamp(1, i64::from(i32::MAX) - 1)
            });
        Some(Self {
            horizontal,
            vertical,
            behind_text,
            z_order: if behind_text {
                z_order - i64::from(i32::MAX)
            } else {
                z_order
            },
            in_cell: !matches!(frame.attribute("layoutInCell"), Some("false" | "0" | "off")),
        })
    }

    fn css(&self, width: f64, height: f64, in_cell: bool) -> Option<String> {
        let (origin, size) = match self.horizontal.reference {
            "page" => (
                "0pt - var(--wl-left) - var(--wl-column-x,0pt)",
                "var(--wl-page-width)",
            ),
            "margin" => ("0pt - var(--wl-column-x,0pt)", "var(--wl-text-width)"),
            "leftMargin" => (
                "0pt - var(--wl-left) - var(--wl-column-x,0pt)",
                "var(--wl-left)",
            ),
            "rightMargin" => (
                "var(--wl-text-width) - var(--wl-column-x,0pt)",
                "var(--wl-right)",
            ),
            "insideMargin" => (
                "var(--wl-inside-x) - var(--wl-column-x,0pt)",
                "var(--wl-inside-width)",
            ),
            "outsideMargin" => (
                "var(--wl-outside-x) - var(--wl-column-x,0pt)",
                "var(--wl-outside-width)",
            ),
            "column" if in_cell => ("-2pt", "100% + 4pt"),
            "column" => ("0pt", "100%"),
            "character" => ("0pt", "0pt"),
            _ => return None,
        };
        let coordinate = self.horizontal.coordinate(origin, size, width);
        let left = if self.horizontal.reference == "character" {
            format!("left:auto;margin-left:{coordinate}")
        } else {
            format!("left:{coordinate}")
        };
        let (origin, size) = match self.vertical.reference {
            "page" => (
                "0pt - var(--wl-top) - var(--wl-area-y,0pt)",
                "var(--wl-page-height)",
            ),
            "margin" => ("0pt - var(--wl-area-y,0pt)", "var(--wl-text-height)"),
            "topMargin" | "insideMargin" => (
                "0pt - var(--wl-top) - var(--wl-area-y,0pt)",
                "var(--wl-top)",
            ),
            "bottomMargin" | "outsideMargin" => (
                "var(--wl-text-height) - var(--wl-area-y,0pt)",
                "var(--wl-bottom)",
            ),
            "paragraph" | "line" if in_cell => ("-2pt", "1lh"),
            "paragraph" | "line" => ("0pt", "1lh"),
            _ => return None,
        };
        let coordinate = self.vertical.coordinate(origin, size, height);
        let top = if !in_cell && matches!(self.vertical.reference, "paragraph" | "line") {
            format!("top:auto;margin-top:{coordinate}")
        } else {
            format!("top:{coordinate}")
        };
        Some(format!(
            "{left};{top};width:{width:.6}pt;height:{height:.6}pt;z-index:{}",
            self.z_order
        ))
    }

    fn wrap(
        &self,
        wrap: Wrap<'_>,
        width: f64,
        height: f64,
        paragraph: &ParagraphMeasure,
    ) -> Option<WrapReservation> {
        if self.behind_text || !matches!(self.vertical.reference, "paragraph" | "line") {
            return None;
        }
        let line_height = f64::from(paragraph.line_height(paragraph.font)) / 20.0;
        let y = self.vertical.point_offset(line_height, height)?;
        let [left, top, right, bottom] = wrap.distances;
        if wrap.top_and_bottom {
            let height = (y + height + bottom).max(0.0);
            return Some(WrapReservation {
                markup: format!(
                    "<span class=\"wl-anchor-origin\" style=\"height:{height:.6}pt\"></span>"
                ),
                block_height: (height * 20.0).ceil() as u32,
                exclusion: None,
            });
        }
        if self.horizontal.reference != "column" {
            return None;
        }
        let paragraph_width = f64::from(paragraph.width) / 20.0;
        let column_width = f64::from(paragraph.column_width) / 20.0;
        let x = self.horizontal.point_offset(column_width, width)?
            - f64::from(paragraph.left_indent) / 20.0;
        let end = (x + width + right).clamp(0.0, paragraph_width);
        let start = (x - left).clamp(0.0, paragraph_width);
        let band_top = (y - top).max(0.0);
        let band_bottom = (height + y + bottom).max(0.0);
        if end <= start || band_bottom <= band_top {
            return None;
        }
        let (side, reserved_width) = match wrap.side {
            Some("left") => ("right", paragraph_width - start),
            Some("right") => ("left", end),
            _ if start > paragraph_width - end => ("right", paragraph_width - start),
            _ => ("left", end),
        };
        let contour = if wrap.distances == [0.0; 4] {
            wrap.contour.and_then(|polygon| {
                let origin = if side == "left" {
                    0.0
                } else {
                    paragraph_width - reserved_width
                };
                contour_css(
                    polygon,
                    [x - origin, y],
                    [width, height],
                    [reserved_width, band_bottom],
                )
            })
        } else {
            None
        };
        let shape = if let Some(polygon) = contour {
            format!(";shape-outside:{polygon}")
        } else if band_top > 0.0 {
            format!(";shape-outside:inset({band_top:.6}pt 0 0 0)")
        } else {
            String::new()
        };
        let origin = if self.vertical.reference == "line" {
            paragraph.height
        } else {
            0
        };
        let indent = if side == "left" {
            paragraph.left_indent
        } else {
            paragraph
                .column_width
                .saturating_sub(paragraph.width + paragraph.left_indent)
        };
        Some(WrapReservation {
            markup: format!("<span class=\"wl-anchor-origin\" style=\"float:{side};width:{reserved_width:.6}pt;height:{band_bottom:.6}pt{shape}\"></span>"),
            block_height: 0,
            exclusion: Some(LineExclusion {
                start: origin.saturating_add((band_top * 20.0).floor() as u32),
                end: origin.saturating_add((band_bottom * 20.0).ceil() as u32),
                width: ((reserved_width * 20.0).ceil() as u32).saturating_add(indent),
                left: side == "left",
            }),
        })
    }
}

fn contour_css(
    polygon: Xml<'_>,
    offset: [f64; 2],
    size: [f64; 2],
    clip: [f64; 2],
) -> Option<String> {
    const MAX_POINTS: usize = 256;
    // Office saves the polygon in the drawing's 21600 by 21600 coordinate space.
    let mut css = String::from("polygon(");
    let mut count = 0;
    for point in polygon.children().filter(|node| node.is_element()) {
        let name = if count == 0 { "start" } else { "lineTo" };
        if !point
            .tag_name()
            .namespace()
            .is_some_and(|namespace| WORD_DRAWING_NS.contains(&namespace))
            || !point.has_tag_name(name)
            || count == MAX_POINTS
        {
            return None;
        }
        let coordinate = |i: usize, attribute| {
            let value = point.attribute(attribute)?.parse::<i32>().ok()?;
            let position = offset[i] + f64::from(value) / 21_600.0 * size[i];
            ((0.0..=clip[i]).contains(&position)).then_some(position)
        };
        let [x, y] = [coordinate(0, "x")?, coordinate(1, "y")?];
        if count > 0 {
            css.push(',');
        }
        use std::fmt::Write as _;
        write!(css, "{x:.6}pt {y:.6}pt").ok()?;
        count += 1;
    }
    if count < 3 {
        return None;
    }
    css.push(')');
    Some(css)
}

impl Renderer<'_, '_, '_> {
    pub(super) fn floating_drawing(
        &mut self,
        frame: Xml<'_>,
        svg: &str,
        width_emu: u32,
        height_emu: u32,
        picture_tag: &str,
    ) -> Result<bool, BoxError> {
        let Some(anchor) = Anchor::read(frame) else {
            return Ok(false);
        };
        let width = points(i64::from(width_emu)).max(0.75);
        let height = points(i64::from(height_emu)).max(0.75);
        self.anchored_drawing(anchor, Wrap::read(frame), svg, width, height, picture_tag)
    }

    pub(super) fn anchored_drawing(
        &mut self,
        anchor: Anchor<'_>,
        wrapping: Option<Wrap<'_>>,
        svg: &str,
        width: f64,
        height: f64,
        picture_tag: &str,
    ) -> Result<bool, BoxError> {
        let in_cell = self.cell_origin.is_some()
            && anchor.in_cell
            && anchor.horizontal.reference == "column"
            && matches!(anchor.vertical.reference, "paragraph" | "line");
        let Some(mut style) = anchor.css(width, height, in_cell) else {
            return Ok(false);
        };
        self.consume_saved_break()?;
        let measure = self.measure.as_mut().unwrap();
        let wrap = wrapping.and_then(|wrap| anchor.wrap(wrap, width, height, measure));
        let wrapped_cell = in_cell && wrap.is_some();
        let block_origin =
            anchor.vertical.reference == "paragraph" && anchor.horizontal.reference != "character";
        if wrapped_cell {
            let column_width = f64::from(measure.column_width) / 20.0;
            let line_height = f64::from(measure.line_height(measure.font)) / 20.0;
            let origin = if block_origin {
                0
            } else {
                measure
                    .width
                    .saturating_sub(measure.remaining)
                    .saturating_sub(measure.excluded_right)
            };
            if let (Some(x), Some(y)) = (
                anchor.horizontal.point_offset(column_width, width),
                anchor.vertical.point_offset(line_height, height),
            ) {
                let x = x - f64::from(measure.left_indent.saturating_add(origin)) / 20.0;
                use std::fmt::Write as _;
                write!(style, ";left:{x:.6}pt;top:{y:.6}pt")?;
            }
        }
        let wrapper = if in_cell {
            Some(if wrapped_cell && !block_origin {
                "wl-cell-origin"
            } else {
                "wl-anchor-origin wl-cell-origin"
            })
        } else if block_origin {
            Some("wl-anchor-origin")
        } else {
            None
        };
        let mut markup =
            wrapper.map_or_else(String::new, |class| format!("<span class=\"{class}\">"));
        markup.push_str(&format!("<img class=\"wl-floating\" alt=\"Word drawing\"{picture_tag} style=\"{style}\" src=\"data:image/svg+xml;base64,"));
        STANDARD.encode_string(svg.as_bytes(), &mut markup);
        markup.push_str("\"/>");
        if wrapper.is_some() {
            markup.push_str("</span>");
        }
        if let Some(reservation) = &wrap {
            markup.push_str(&reservation.markup);
        }
        if markup.len() > MAX_OUTPUT.saturating_sub(self.out.len()) {
            return Ok(false);
        }
        if let Some(reservation) = wrap {
            measure.height = measure.height.saturating_add(reservation.block_height);
            if let Some(exclusion) = reservation.exclusion {
                measure.exclude(exclusion);
            } else {
                measure.update_exclusions();
            }
        }
        if in_cell && !wrapped_cell {
            let origin = self.cell_origin.as_mut().unwrap();
            self.out.insert_str(*origin, &markup);
            *origin += markup.len();
            measure.prefix_end += markup.len();
        } else if block_origin {
            self.out.insert_str(measure.prefix_end, &markup);
            measure.prefix_end += markup.len();
        } else {
            self.out.push_str(&markup);
        }
        measure.floating_content = true;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{render_word_layout, LineExclusion, LineSpacing, ParagraphMeasure};

    #[test]
    fn full_width_break_keeps_future_wraps() {
        let mut measure =
            ParagraphMeasure::new(2000, [0, 0], 0, LineSpacing::Multiple(240), None, None, 720);
        measure.exclude(LineExclusion {
            start: 0,
            end: 400,
            width: 500,
            left: true,
        });
        measure.exclude(LineExclusion {
            start: 1200,
            end: 1600,
            width: 500,
            left: false,
        });
        assert_eq!(measure.end_line_below_wrap(240), 112);
        assert_eq!(measure.height, 400);
        assert_eq!(measure.remaining, 2000);
        assert_eq!(measure.exclusions.len(), 1);
        assert_eq!(measure.exclusions[0].start, 1200);
        assert_eq!(measure.end_line_below_wrap(240), 0);
        assert_eq!(measure.exclusions.len(), 1);

        let mut measure =
            ParagraphMeasure::new(2000, [0, 0], 0, LineSpacing::Multiple(240), None, None, 720);
        measure.exclude(LineExclusion {
            start: 288,
            end: 900,
            width: 500,
            left: false,
        });
        assert_eq!(measure.end_line_below_wrap(240), 0);
        assert_eq!(measure.height, 288);
        assert_eq!(measure.remaining, 1500);
    }

    #[test]
    fn full_width_break_without_wrap_keeps_widow_control() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body><w:p><w:r><w:t>Filler</w:t></w:r></w:p>
          <w:p><w:r><w:t>Alpha</w:t><w:br/><w:t>Beta</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="6000" w:h="650"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>
          </w:body></w:document>"#;
        let ordinary = render_word_layout(xml, None).unwrap();
        let cleared =
            render_word_layout(&xml.replace("<w:br/>", r#"<w:br w:clear="all"/>"#), None).unwrap();
        assert_eq!(ordinary, cleared);
        let pages: Vec<_> = cleared.split("<div class=\"wl-page\" ").skip(1).collect();
        assert_eq!(pages.len(), 2);
        assert!(!pages[0].contains("Alpha"));
        assert!(pages[1].contains("Alpha") && pages[1].contains("Beta"));
    }

    #[test]
    fn full_width_break_uses_the_floating_height_for_pagination() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
          xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
          xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
          xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>
          <w:p><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="column"><wp:align>left</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="254000" cy="812800"/>
            <wp:wrapSquare wrapText="right"/><wp:docPr id="1"/>
            <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
              <wps:wsp><wps:spPr><a:prstGeom prst="rect"/></wps:spPr></wps:wsp>
            </a:graphicData></a:graphic>
          </wp:anchor></w:drawing><w:t>Beside</w:t></w:r></w:p>
          <w:p><w:r><w:t>Before</w:t><w:br w:clear="all"/><w:t>After</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="6000" w:h="1470"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
          </w:body></w:document>"#;
        let page = "<div class=\"wl-page\" ";
        let line_break = "<br/><span class=\"wl-wrap-clearance-line\"";
        for kind in ["", " w:type=\"textWrapping\""] {
            let xml = xml.replace("w:clear=\"all\"", &format!("w:clear=\"all\"{kind}"));
            let html = render_word_layout(&xml, None).unwrap();
            let pages: Vec<_> = html.split(page).skip(1).collect();
            assert_eq!(pages.len(), 2, "{html}");
            assert!(
                pages[0].contains("Before") && pages[0].contains(line_break),
                "{html}"
            );
            assert!(
                pages[1].contains("After") && !pages[1].contains("Before"),
                "{html}"
            );
        }

        let ordinary_break = xml.replace(" w:clear=\"all\"", "");
        let html = render_word_layout(&ordinary_break, None).unwrap();
        assert_eq!(html.matches(page).count(), 1, "{html}");
        assert!(!html.contains(line_break));
        assert!(html.contains("After"));

        let page_break = xml.replace("w:clear=\"all\"", "w:type=\"page\" w:clear=\"all\"");
        let html = render_word_layout(&page_break, None).unwrap();
        assert_eq!(html.matches(page).count(), 2, "{html}");
        assert!(!html.contains(line_break));

        let flowing = ordinary_break
            .replace("w:h=\"1470\"", "w:h=\"1728\"")
            .replace(
                "<w:t>Beside</w:t>",
                "<w:t>B1</w:t><w:br/><w:t>B2</w:t><w:br/><w:t>B3</w:t>",
            )
            .replace(
                "<w:t>Before</w:t><w:br/><w:t>After</w:t>",
                "<w:t>T1</w:t><w:br/><w:t>T2</w:t><w:br/><w:t>T3</w:t><w:br/><w:t>T4</w:t>",
            );
        let final_html = render_word_layout(&flowing, None).unwrap();
        let revised = flowing.replace(
            "<w:t>T4</w:t></w:r>",
            r#"<w:t>T4</w:t></w:r><w:del w:id="9"><w:r><w:br w:clear="all"/></w:r></w:del>"#,
        );
        assert_eq!(render_word_layout(&revised, None).unwrap(), final_html);
    }

    #[test]
    fn tight_wrap_uses_saved_contour_and_reserves_the_offset_line_band() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
          xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
          xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
          xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>
          <w:p><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
            <wp:extent cx="254000" cy="254000"/>
            <wp:wrapTight wrapText="right"><wp:wrapPolygon>
                <wp:start x="0" y="0"/><wp:lineTo x="21600" y="10800"/><wp:lineTo x="0" y="21600"/>
            </wp:wrapPolygon></wp:wrapTight>
            <wp:docPr id="1"/>
            <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
              <wps:wsp><wps:spPr><a:prstGeom prst="triangle"/></wps:spPr></wps:wsp>
            </a:graphicData></a:graphic>
          </wp:anchor></w:drawing><w:t>Wrapped text</w:t></w:r></w:p>
          </w:body></w:document>"#;
        let html = render_word_layout(xml, None).unwrap();
        assert!(html.contains("float:left;width:20.000000pt;height:30.000000pt;shape-outside:polygon(0.000000pt 10.000000pt,20.000000pt 20.000000pt,0.000000pt 30.000000pt)"), "{html}");
        let invalid = xml.replace("x=\"21600\" y=\"10800\"", "x=\"99999\" y=\"10800\"");
        let html = render_word_layout(&invalid, None).unwrap();
        assert!(html.contains("shape-outside:inset(10.000000pt 0 0 0)"));
        assert!(!html.contains("shape-outside:polygon"));
    }

    #[test]
    fn square_wrap_reserves_the_column_aligned_drawing_space() {
        for (position, wrap_text, indent, expected_side, expected_width) in [
            ("<wp:align>right</wp:align>", "left", "", "right", 20.0),
            ("<wp:align>left</wp:align>", "right", "", "left", 20.0),
            (
                "<wp:align>center</wp:align>",
                "left",
                r#"<w:pPr><w:ind w:left="200" w:right="100"/></w:pPr>"#,
                "right",
                105.0,
            ),
            (
                "<wp14:pctPosHOffset>30000</wp14:pctPosHOffset>",
                "right",
                "",
                "left",
                80.0,
            ),
        ] {
            let xml = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>
            <w:p>{indent}<w:r><w:drawing><wp:anchor>
              <wp:positionH relativeFrom="column">{position}</wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
              <wp:extent cx="254000" cy="127000"/><wp:wrapSquare wrapText="{wrap_text}"/><wp:docPr id="1"/>
              <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                <wps:wsp><wps:spPr><a:prstGeom prst="rect"/></wps:spPr></wps:wsp>
              </a:graphicData></a:graphic>
            </wp:anchor></w:drawing><w:t>Wrapped paragraph</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="4000"/><w:pgMar w:left="0" w:right="0"/></w:sectPr>
            </w:body></w:document>"#
            );
            let html = render_word_layout(&xml, None).unwrap();
            let reservation =
                format!("float:{expected_side};width:{expected_width:.6}pt;height:10.000000pt");
            assert!(
                html.contains("<img class=\"wl-floating\"") && html.contains(&reservation),
                "{position}: {html}"
            );
            assert!(html.find(&reservation).unwrap() < html.find("Wrapped paragraph").unwrap());
        }
    }
}
