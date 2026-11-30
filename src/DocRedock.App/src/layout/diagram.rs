//! Reconstruct bounded SmartArt layouts from their semantic and layout parts.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
};

use crate::model::BoxError;

use super::{
    assets, child, drawing, escaped, fill_child, is_element, is_on, parse_xml, Frame, Paint, Theme,
    Xml, DIAGRAM_NS, DRAWING_NS, MAX_SVG_BYTES,
};

const MAX_NODES: usize = 64;
const MAX_RECORDS: usize = 1024;
const LAYOUT_PREFIX: &str = "urn:microsoft.com/office/officeart/2005/8/layout/";

#[derive(Clone, Copy)]
enum LayoutKind {
    Process,
    BlockList,
}

#[derive(Clone, Copy)]
enum Direction {
    LeftToRight,
    RightToLeft,
    TopToBottom,
    BottomToTop,
}

impl Direction {
    fn reversed(self) -> bool {
        matches!(self, Self::RightToLeft | Self::BottomToTop)
    }

    fn vertical(self) -> bool {
        matches!(self, Self::TopToBottom | Self::BottomToTop)
    }
}

fn diagram<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    child(node, DIAGRAM_NS, name)
}

fn tagged<'a, 'i>(node: Xml<'a, 'i>, name: &'a str) -> impl Iterator<Item = Xml<'a, 'i>> {
    node.children()
        .filter(move |&child| is_element(child, DIAGRAM_NS, name))
}

fn hidden(node: Xml<'_, '_>) -> bool {
    is_on(node.attribute("hidden")) || matches!(node.attribute("show"), Some("0" | "false"))
}

fn identifier<'a>(node: Xml<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute(name)
        .filter(|id| (1..=256).contains(&id.len()))
}

fn point_kind<'a>(node: Xml<'a, '_>) -> &'a str {
    node.attribute("type").unwrap_or("node")
}

fn model_points<'a, 'i>(root: Xml<'a, 'i>) -> Option<(&'a str, HashMap<&'a str, Xml<'a, 'i>>)> {
    let mut points = HashMap::new();
    let mut doc = None;
    for point in tagged(diagram(root, "ptLst")?, "pt") {
        let id = identifier(point, "modelId")?;
        if points.len() == MAX_RECORDS || points.insert(id, point).is_some() {
            return None;
        }
        if point_kind(point) == "doc" && doc.replace(id).is_some() {
            return None;
        }
    }
    Some((doc?, points))
}

fn ordered_points<'a, 'i>(
    root: Xml<'a, 'i>,
    doc: &str,
    points: &HashMap<&str, Xml<'a, 'i>>,
) -> Option<Vec<Xml<'a, 'i>>> {
    let mut order = Vec::new();
    let mut seen = HashSet::new();
    let mut blocked = HashSet::new();
    let mut parents = HashMap::new();
    let mut associations = Vec::new();
    for (index, connection) in tagged(diagram(root, "cxnLst")?, "cxn").enumerate() {
        if index == MAX_RECORDS {
            return None;
        }
        let source = identifier(connection, "srcId")?;
        let target = identifier(connection, "destId")?;
        let source_point = *points.get(source)?;
        let target_point = *points.get(target)?;
        match connection.attribute("type").unwrap_or("parOf") {
            "parOf" if source == doc && point_kind(target_point) == "node" => {
                if order.len() == MAX_NODES || !seen.insert(target) {
                    return None;
                }
                order.push((connection.attribute("srcOrd")?.parse::<u32>().ok()?, target));
            }
            "presOf" if point_kind(target_point) == "pres" => {
                if point_kind(source_point) == "node" {
                    associations.push((source, target));
                }
            }
            "presParOf"
                if point_kind(source_point) == "pres" && point_kind(target_point) == "pres" =>
            {
                if parents.insert(target, source).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if !acyclic(&parents) {
        return None;
    }
    for (&id, &point) in points
        .iter()
        .filter(|(_, point)| point_kind(**point) == "pres")
    {
        if let Some(semantic) = diagram(point, "prSet").and_then(|props| {
            identifier(props, "presAssocID").or_else(|| identifier(props, "presAssocId"))
        }) {
            associations.push((semantic, id));
        }
    }
    for (semantic, mut presentation) in associations {
        loop {
            if hidden_presentation(points[presentation]) {
                blocked.insert(semantic);
                break;
            }
            let Some(&parent) = parents.get(presentation) else {
                break;
            };
            presentation = parent;
        }
    }
    order.sort_unstable_by_key(|&(order, _)| order);
    if order.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(
        order
            .into_iter()
            .filter_map(|(_, id)| {
                let point = points[id];
                let props = diagram(point, "prSet");
                (!blocked.contains(id)
                    && !hidden(point)
                    && !diagram(point, "spPr").is_some_and(hidden)
                    && !props.is_some_and(|node| hidden(node) || is_on(node.attribute("phldr"))))
                .then_some(point)
            })
            .collect(),
    )
}

fn acyclic(parents: &HashMap<&str, &str>) -> bool {
    let mut checked = HashSet::new();
    let mut active = HashSet::new();
    for &child in parents.keys() {
        let mut node = child;
        while !checked.contains(node) {
            let Some(&parent) = parents.get(node) else {
                break;
            };
            if !active.insert(node) {
                return false;
            }
            node = parent;
        }
        checked.extend(active.drain());
    }
    true
}

fn hidden_presentation(point: Xml<'_, '_>) -> bool {
    hidden(point)
        || diagram(point, "prSet")
            .is_some_and(|props| hidden(props) || is_on(props.attribute("phldr")))
        || diagram(point, "spPr").is_some_and(|props| hidden(props))
}

fn parse_layout(root: Xml<'_, '_>, doc_point: Xml<'_, '_>) -> Option<(LayoutKind, Direction)> {
    let id = root.attribute("uniqueId")?.strip_prefix(LAYOUT_PREFIX)?;
    let vertical = id == "process2";
    let kind = match id {
        "process1" | "process1#1" | "process2" => LayoutKind::Process,
        "default" => LayoutKind::BlockList,
        _ => return None,
    };
    let properties = diagram(doc_point, "prSet");
    if let Some(model_id) = properties.and_then(|props| props.attribute("loTypeId")) {
        if model_id.strip_prefix(LAYOUT_PREFIX)?.split('#').next()? != id.split('#').next()? {
            return None;
        }
    }
    let layout = diagram(root, "layoutNode")?;
    if tagged(root, "layoutNode").count() != 1 || hidden(layout) {
        return None;
    }
    let layout_direction = |from| match diagram(from, "dir").and_then(|node| node.attribute("val"))
    {
        None | Some("norm") => Some(false),
        Some("rev") => Some(true),
        _ => None,
    };
    let reversed = if let Some(vars) = properties
        .and_then(|props| diagram(props, "presLayoutVars"))
        .filter(|vars| diagram(*vars, "dir").is_some())
    {
        layout_direction(vars)?
    } else if let Some(vars) = diagram(layout, "varLst") {
        layout_direction(vars)?
    } else {
        false
    };
    let (algorithm, choose_direction) = layout_algorithm(layout, reversed)?;
    let repeated = diagram(layout, "forEach")?;
    if tagged(layout, "forEach").count() != 1 || !selector(repeated, "ch", "node") {
        return None;
    }
    let block = diagram(repeated, "layoutNode")?;
    let text_choice = if vertical && diagram(block, "alg").is_none() {
        Some(vertical_text_choice(block)?)
    } else {
        None
    };
    if tagged(repeated, "layoutNode").count() != 1
        || hidden(block)
        || (text_choice.is_none()
            && diagram(block, "alg").and_then(|node| node.attribute("type")) != Some("tx"))
        || !selector(diagram(block, "presOf")?, "desOrSelf", "node")
    {
        return None;
    }

    // A known identifier alone does not make a custom or modified layout safe to reconstruct.
    let shape = match kind {
        LayoutKind::Process => "roundRect",
        LayoutKind::BlockList => "rect",
    };
    let expected_shape = diagram(block, "shape")?;
    let root_choose = diagram(layout, "choose");
    if expected_shape.attribute("type") != Some(shape)
        || hidden(expected_shape)
        || is_on(expected_shape.attribute("hideGeom"))
        || layout.descendants().any(|node| {
            node.is_element()
                && (hidden(node) && !is_element(node, DIAGRAM_NS, "shape")
                    || assets::relationship(node, "blip").is_some()
                    || is_element(node, DIAGRAM_NS, "choose")
                        && Some(node) != root_choose
                        && Some(node) != text_choice
                    || is_element(node, DIAGRAM_NS, "forEach")
                        && node != repeated
                        && (node.parent() != Some(repeated)
                            || node.attribute("axis") != Some("followSib")
                            || node.attribute("ptType") != Some("sibTrans")
                            || node.attribute("cnt") != Some("1"))
                    || is_element(node, DIAGRAM_NS, "shape")
                        && node != expected_shape
                        && !matches!(node.attribute("type"), None | Some("none" | "conn" | "sp")))
        })
    {
        return None;
    }
    let params = |name| {
        tagged(algorithm, "param")
            .find(|node| node.attribute("type") == Some(name))
            .and_then(|node| node.attribute("val"))
    };
    let direction = match (kind, algorithm.attribute("type")) {
        (LayoutKind::Process, Some("lin")) if vertical => {
            if params("linDir") != Some("fromT") {
                return None;
            }
            Direction::TopToBottom
        }
        (LayoutKind::Process, Some("lin")) => match params("linDir") {
            None if reversed && !choose_direction => Direction::RightToLeft,
            None | Some("fromL") => Direction::LeftToRight,
            Some("fromR") => Direction::RightToLeft,
            Some("fromT") => Direction::TopToBottom,
            Some("fromB") => Direction::BottomToTop,
            _ => return None,
        },
        (LayoutKind::BlockList, Some("snake"))
            if params("flowDir") == Some("row") && params("contDir") == Some("sameDir") =>
        {
            match params("grDir") {
                Some("tL") => Direction::LeftToRight,
                Some("tR") => Direction::RightToLeft,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((kind, direction))
}

// The Office Vertical Process layout chooses between two text algorithms.
// Both branches remain plain text and no child semantic nodes are accepted.
fn vertical_text_choice<'a, 'i>(block: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    let choice = diagram(block, "choose")?;
    let deep = diagram(choice, "if")?;
    let flat = diagram(choice, "else")?;
    let text_only = |branch| {
        tagged(branch, "alg").count() == 1
            && diagram(branch, "alg").and_then(|alg| alg.attribute("type")) == Some("tx")
            && branch
                .children()
                .filter(|node| node.is_element())
                .all(|node| matches!(node.tag_name().name(), "alg" | "constrLst" | "ruleLst"))
    };
    (tagged(block, "choose").count() == 1
        && choice.children().filter(|node| node.is_element()).count() == 2
        && deep.attribute("axis") == Some("root des")
        && deep.attribute("ptType") == Some("all node")
        && deep.attribute("func") == Some("maxDepth")
        && deep.attribute("op") == Some("gt")
        && deep.attribute("val") == Some("1")
        && text_only(deep)
        && text_only(flat))
    .then_some(choice)
}

fn selector(node: Xml<'_, '_>, axis: &str, point: &str) -> bool {
    node.attribute("axis") == Some(axis)
        && node.attribute("ptType") == Some(point)
        && ["cnt", "st", "step", "ref", "hideLastTrans"]
            .into_iter()
            .all(|name| node.attribute(name).is_none())
}

fn layout_algorithm<'a, 'i>(layout: Xml<'a, 'i>, reversed: bool) -> Option<(Xml<'a, 'i>, bool)> {
    if let Some(algorithm) = diagram(layout, "alg") {
        return diagram(layout, "choose")
            .is_none()
            .then_some((algorithm, false));
    }
    let choose = diagram(layout, "choose")?;
    let condition = diagram(choose, "if")?;
    if tagged(choose, "if").count() != 1
        || condition.attribute("func") != Some("var")
        || condition.attribute("arg") != Some("dir")
        || condition.attribute("op") != Some("equ")
        || condition.attribute("val") != Some("norm")
    {
        return None;
    }
    let branch = if reversed {
        diagram(choose, "else")?
    } else {
        condition
    };
    Some((diagram(branch, "alg")?, true))
}

fn visible_run(properties: [Option<Xml<'_, '_>>; 4], theme: &Theme) -> bool {
    if properties.into_iter().flatten().any(hidden) {
        return false;
    }
    match properties.into_iter().flatten().find_map(fill_child) {
        None => true,
        Some(fill) if is_element(fill, DRAWING_NS, "solidFill") => {
            matches!(fill.children().find_map(|node| theme.color(node)), Some(Paint::Solid { alpha, .. }) if alpha > 0.0)
        }
        _ => false,
    }
}

fn labels(point: Xml<'_, '_>, theme: &Theme) -> Option<Vec<String>> {
    let Some(body) = diagram(point, "t").filter(|node| !hidden(*node)) else {
        return Some(Vec::new());
    };
    if drawing(body, "bodyPr").is_some_and(hidden) {
        return Some(Vec::new());
    }
    let mut lines = Vec::new();
    for paragraph in body
        .children()
        .filter(|&node| is_element(node, DRAWING_NS, "p") && !hidden(node))
    {
        let props = drawing(paragraph, "pPr");
        let depth = props
            .and_then(|node| node.attribute("lvl"))
            .unwrap_or("0")
            .parse::<u32>()
            .ok()?;
        if depth > 8 || lines.len() == 8 {
            return None;
        }
        let list = drawing(body, "lstStyle");
        let default = list.and_then(|list| {
            drawing(list, &format!("lvl{}pPr", depth + 1)).or_else(|| drawing(list, "defPPr"))
        });
        if props.is_some_and(hidden) || default.is_some_and(hidden) {
            continue;
        }
        let mut line = String::new();
        let mut has_break = false;
        for run in paragraph
            .children()
            .filter(|&node| node.is_element() && !hidden(node))
        {
            if is_element(run, DRAWING_NS, "br") {
                lines.push(std::mem::take(&mut line));
                if lines.len() == 8 {
                    return None;
                }
                has_break = true;
                continue;
            }
            if !is_element(run, DRAWING_NS, "r") && !is_element(run, DRAWING_NS, "fld") {
                continue;
            }
            let field_props = drawing(run, "pPr");
            if field_props.is_some_and(hidden) {
                continue;
            }
            if visible_run(
                [
                    drawing(run, "rPr"),
                    field_props.and_then(|node| drawing(node, "defRPr")),
                    props.and_then(|node| drawing(node, "defRPr")),
                    default.and_then(|node| drawing(node, "defRPr")),
                ],
                theme,
            ) {
                if let Some(value) = drawing(run, "t")
                    .filter(|node| !hidden(*node))
                    .and_then(|node| node.text())
                {
                    if line.len().saturating_add(value.len()) > 512 {
                        return None;
                    }
                    line.push_str(value);
                }
            }
        }
        if !line.is_empty() || has_break {
            lines.push(line);
        }
    }
    Some(lines)
}

struct Card {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn cards(
    kind: LayoutKind,
    direction: Direction,
    count: usize,
    width: f64,
    height: f64,
) -> Vec<Card> {
    let gap = match kind {
        LayoutKind::Process => 0.4,
        LayoutKind::BlockList => 0.1,
    };
    let n = count as f64;
    let mut cols = count;
    let mut rows = 1;
    let (card_w, card_h) = if direction.vertical() {
        cols = 1;
        rows = count;
        let h = (height / (n + (n - 1.0) * gap)).min(width * 0.6);
        (h / 0.6, h)
    } else {
        let mut best = 0.0f64;
        let options = if matches!(kind, LayoutKind::Process) {
            count..=count
        } else {
            1..=count
        };
        for c in options {
            let r = count.div_ceil(c);
            let (cf, rf) = (c as f64, r as f64);
            let candidate =
                (width / (cf + (cf - 1.0) * gap)).min(height / (0.6 * (rf + (rf - 1.0) * gap)));
            if candidate >= best {
                best = candidate;
                cols = c;
                rows = r;
            }
        }
        (best, best * 0.6)
    };
    let top = (height - card_h * (rows as f64 + (rows - 1) as f64 * gap)) / 2.0;
    (0..count)
        .map(|index| {
            let row = index / cols;
            let row_count = (count - row * cols).min(cols);
            let mut column = index % cols;
            if direction.reversed() && !direction.vertical() {
                column = row_count - 1 - column
            }
            let row = if direction.reversed() && direction.vertical() {
                rows - 1 - row
            } else {
                row
            };
            let left = (width - card_w * (row_count as f64 + (row_count - 1) as f64 * gap)) / 2.0;
            Card {
                x: left + column as f64 * card_w * (1.0 + gap),
                y: top + row as f64 * card_h * (1.0 + gap),
                width: card_w,
                height: card_h,
            }
        })
        .collect()
}

fn arrow(
    out: &mut String,
    a: &Card,
    b: &Card,
    direction: Direction,
    paint: &Paint,
) -> std::fmt::Result {
    let vertical = direction.vertical();
    let (a, b, half, cross) = if vertical {
        (
            a.y + a.height / 2.0,
            b.y + b.height / 2.0,
            a.height / 2.0,
            a.x + a.width / 2.0,
        )
    } else {
        (
            a.x + a.width / 2.0,
            b.x + b.width / 2.0,
            a.width / 2.0,
            a.y + a.height / 2.0,
        )
    };
    let sign = (b - a).signum();
    let start = a + sign * half * 1.08;
    let tip = b - sign * half * 1.08;
    let head = tip - (tip - start) * 0.45;
    let w = (tip - start).abs() * 0.28;
    let point = |along, cross| {
        if vertical {
            format!("{cross:.3},{along:.3}")
        } else {
            format!("{along:.3},{cross:.3}")
        }
    };
    let p = [
        point(start, cross - w / 2.0),
        point(head, cross - w / 2.0),
        point(head, cross - w),
        point(tip, cross),
        point(head, cross + w),
        point(head, cross + w / 2.0),
        point(start, cross + w / 2.0),
    ];
    write!(
        out,
        r#"<polygon points="{}" {} />"#,
        p.join(" "),
        paint.attributes("fill")
    )
}

pub(super) fn render(
    out: &mut String,
    data_xml: &str,
    layout_xml: &str,
    frame: Frame,
    theme: &Theme,
) -> Result<bool, BoxError> {
    let (Ok(data), Ok(layout)) = (parse_xml(data_xml), parse_xml(layout_xml)) else {
        return Ok(false);
    };
    let (data, layout) = (data.root_element(), layout.root_element());
    if !is_element(data, DIAGRAM_NS, "dataModel") || !is_element(layout, DIAGRAM_NS, "layoutDef") {
        return Ok(false);
    }
    if hidden(data) || hidden(layout) {
        return Ok(true);
    }
    let Some((doc, points)) = model_points(data) else {
        return Ok(false);
    };
    if hidden(points[doc]) || diagram(points[doc], "prSet").is_some_and(hidden) {
        return Ok(true);
    }
    let Some((kind, direction)) = parse_layout(layout, points[doc]) else {
        return Ok(false);
    };
    // The simplified connector has no positioned label model. Do not
    // silently render a partial layout when a transition carries text.
    if points.values().any(|&point| {
        matches!(point_kind(point), "sibTrans" | "parTrans")
            && diagram(point, "t").is_some_and(|text| {
                text.descendants().any(|child| {
                    is_element(child, DRAWING_NS, "t")
                        && child.text().is_some_and(|value| !value.trim().is_empty())
                })
            })
    }) {
        return Ok(false);
    }
    let Some(points) = ordered_points(data, doc, &points) else {
        return Ok(false);
    };
    if points.is_empty() || frame.width < 16.0 || frame.height < 16.0 {
        return Ok(false);
    }
    let Some(labels) = points
        .iter()
        .map(|&point| labels(point, theme))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(false);
    };
    let (width, height) = (frame.width, frame.height);
    let label_height = (height * 0.12).min(14.0);
    let cards = cards(kind, direction, labels.len(), width, height - label_height);
    if cards
        .iter()
        .any(|item| item.width < 10.0 || item.height < 8.0)
    {
        return Ok(false);
    }
    write!(
        out,
        r#"<svg data-docredock-kind="smartart" data-docredock-status="inferred" width="{width:.3}" height="{height:.3}" viewBox="0 0 {width:.3} {height:.3}" overflow="hidden"><desc>SmartArt reconstructed from its internal semantic model and layout. Geometry and styling are approximate.</desc>"#
    )?;
    let paint = theme.accent(0);
    if matches!(kind, LayoutKind::Process) {
        for pair in cards.windows(2) {
            arrow(out, &pair[0], &pair[1], direction, &paint)?;
        }
    }
    for (card, label) in cards.iter().zip(labels) {
        let Card {
            x,
            y,
            width,
            height,
        } = *card;
        let radius = if matches!(kind, LayoutKind::Process) {
            width.min(height) * 0.105
        } else {
            0.0
        };
        let text = Paint::solid("242424");
        write!(
            out,
            r##"<g><rect x="{x:.3}" y="{y:.3}" width="{width:.3}" height="{height:.3}" rx="{radius:.3}" fill="#FFFFFF" {} />"##,
            paint.attributes("stroke")
        )?;
        let max_chars = label
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(1) as f64;
        let font = ((width * 0.9 / max_chars)
            .min(height * 0.92 / (label.len().max(1) as f64 * 1.25)))
        .min(18.0);
        let center = x + width / 2.0;
        let origin = y + (height - font * 1.25 * label.len() as f64) / 2.0 + font;
        for (index, line) in label.iter().enumerate() {
            let baseline = origin + index as f64 * font * 1.25;
            write!(
                out,
                r#"<text x="{center:.3}" y="{baseline:.3}" font-size="{font:.3}" font-family="sans-serif" text-anchor="middle" {} xml:space="preserve">"#,
                text.attributes("fill")
            )?;
            escaped(out, line);
            out.push_str("</text>");
        }
        out.push_str("</g>");
    }
    let font = label_height * 0.78;
    let baseline = height - label_height * 0.16;
    write!(
        out,
        r##"<text x="0" y="{baseline:.3}" font-size="{font:.3}" font-family="sans-serif" fill="#444444">Inferred SmartArt</text></svg>"##
    )?;
    if out.len() > MAX_SVG_BYTES {
        return Err("Rendered PowerPoint slide exceeds 16 MiB.".into());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Matrix;

    #[test]
    fn reconstructs_flat_vertical_process_and_refuses_labelled_connectors() {
        let layout = r#"<d:layoutDef xmlns:d="http://schemas.openxmlformats.org/drawingml/2006/diagram" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/process2">
          <d:layoutNode name="linearFlow"><d:alg type="lin"><d:param type="linDir" val="fromT"/></d:alg>
            <d:forEach axis="ch" ptType="node">
              <d:layoutNode name="node">
                <d:choose><d:if axis="root des" ptType="all node" func="maxDepth" op="gt" val="1"><d:alg type="tx"/></d:if>
                  <d:else><d:alg type="tx"/></d:else></d:choose>
                <d:shape type="roundRect"/><d:presOf axis="desOrSelf" ptType="node"/>
              </d:layoutNode>
              <d:forEach axis="followSib" ptType="sibTrans" cnt="1"><d:layoutNode name="sibTrans"><d:alg type="conn"/>
                <d:shape type="conn"/><d:presOf axis="self"/></d:layoutNode>
              </d:forEach>
            </d:forEach>
          </d:layoutNode></d:layoutDef>"#;
        let data = r#"<d:dataModel xmlns:d="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <d:ptLst><d:pt modelId="root" type="doc"/>
           <d:pt modelId="one"><d:t><a:p><a:r><a:t>One</a:t></a:r></a:p></d:t></d:pt>
           <d:pt modelId="two"><d:t><a:p><a:r><a:t>Two</a:t></a:r></a:p></d:t></d:pt>
           <d:pt modelId="transition" type="sibTrans"/></d:ptLst>
          <d:cxnLst><d:cxn srcId="root" destId="one" srcOrd="0"/>
            <d:cxn srcId="root" destId="two" srcOrd="1"/>
          </d:cxnLst></d:dataModel>"#;
        let frame = Frame {
            width: 240.0,
            height: 250.0,
            matrix: Matrix::IDENTITY,
        };
        let mut svg = String::new();
        assert!(render(&mut svg, data, layout, frame, &Theme::default()).unwrap());
        let parsed = parse_xml(&svg).unwrap();
        let label_y = |text| {
            parsed
                .descendants()
                .find(|n| n.has_tag_name("text") && n.text() == Some(text))
                .unwrap()
                .attribute("y")
                .unwrap()
                .parse::<f64>()
                .unwrap()
        };
        assert!(label_y("One") < label_y("Two"));
        assert!(svg.contains("<polygon") && svg.contains("status=\"inferred\""));
        let labelled = data.replace(
            r#"type="sibTrans"/>"#,
            r#"type="sibTrans"><d:t><a:p><a:r><a:t>Connector label</a:t></a:r></a:p></d:t></d:pt>"#,
        );
        let mut rejected = String::new();
        assert!(!render(&mut rejected, &labelled, layout, frame, &Theme::default()).unwrap());
        assert!(rejected.is_empty());
    }

    #[test]
    fn renders_only_visible_semantic_points_in_block_list_order() {
        let data = r#"<d:dataModel xmlns:d="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <d:ptLst><d:pt modelId="root" type="doc"/>
            <d:pt modelId="b"><d:t><a:p><a:r><a:t>second</a:t></a:r></a:p></d:t></d:pt>
            <d:pt modelId="a"><d:prSet custT="1"/><d:t><a:p><a:r><a:t>first</a:t></a:r></a:p></d:t></d:pt>
            <d:pt modelId="c"><d:t><a:p><a:r><a:t>HIDDEN-BY-PRESENTATION</a:t></a:r></a:p></d:t></d:pt>
            <d:pt modelId="p" type="pres" hidden="1"/><d:pt modelId="q" type="pres"/>
            <d:pt modelId="z" type="pres"><d:prSet custT="1" presAssocID="b"/></d:pt>
            <d:pt modelId="s"><d:prSet phldr="1"/><d:t><a:p><a:r><a:t>HIDDEN-PLACEHOLDER</a:t></a:r></a:p></d:t></d:pt>
          </d:ptLst><d:cxnLst>
            <d:cxn modelId="cb" srcId="root" destId="b" srcOrd="2" destOrd="0"/>
            <d:cxn modelId="ca" srcId="root" destId="a" srcOrd="0" destOrd="0"/>
            <d:cxn modelId="cc" srcId="root" destId="c" srcOrd="1" destOrd="0"/>
            <d:cxn modelId="cs" srcId="root" destId="s" srcOrd="3" destOrd="0"/>
            <d:cxn modelId="cq" srcId="c" destId="q" type="presOf" srcOrd="0" destOrd="0"/>
            <d:cxn modelId="cp" srcId="p" destId="q" type="presParOf" srcOrd="0" destOrd="0"/>
          </d:cxnLst></d:dataModel>"#;
        let layout = r#"<d:layoutDef xmlns:d="http://schemas.openxmlformats.org/drawingml/2006/diagram" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/default">
          <d:layoutNode name="root"><d:alg type="snake"><d:param type="grDir" val="tR"/><d:param type="flowDir" val="row"/><d:param type="contDir" val="sameDir"/></d:alg>
            <d:forEach axis="ch" ptType="node"><d:layoutNode name="node"><d:alg type="tx"/><d:shape type="rect"/><d:presOf axis="desOrSelf" ptType="node"/></d:layoutNode></d:forEach>
          </d:layoutNode></d:layoutDef>"#;
        let frame = Frame {
            width: 250.0,
            height: 90.0,
            matrix: Matrix::IDENTITY,
        };
        let mut svg = String::new();
        assert!(render(&mut svg, data, layout, frame, &Theme::default()).unwrap());
        let doc = parse_xml(&svg).unwrap();
        let labels = doc
            .descendants()
            .filter(|node| node.has_tag_name("text"))
            .collect::<Vec<_>>();
        assert_eq!(labels[0].text(), Some("first"));
        assert_eq!(labels[1].text(), Some("second"));
        let x = |node: Xml<'_, '_>| node.attribute("x").unwrap().parse::<f64>().unwrap();
        assert!(x(labels[0]) > x(labels[1]));
        assert!(!svg.contains("HIDDEN-") && !svg.contains("<polygon"));

        let cycle = data.replace("</d:cxnLst>", r#"<d:cxn modelId="reverse" srcId="q" destId="p" type="presParOf" srcOrd="0" destOrd="0"/></d:cxnLst>"#);
        svg.clear();
        assert!(!render(&mut svg, &cycle, layout, frame, &Theme::default()).unwrap());
        assert!(svg.is_empty());
    }

    #[test]
    fn preserves_explicit_breaks_and_cached_fields_with_effective_run_visibility() {
        let xml = r#"<d:pt xmlns:d="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <d:t><a:p><a:pPr><a:defRPr><a:noFill/></a:defRPr></a:pPr>
            <a:r><a:rPr><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:rPr><a:t>First</a:t></a:r>
            <a:r><a:t>HIDDEN-INHERITED</a:t></a:r><a:br/>
            <a:fld id="{00000000-0000-0000-0000-000000000001}" type="slidenum"><a:rPr><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:rPr><a:t>Last saved field 3</a:t></a:fld>
          </a:p></d:t></d:pt>"#;
        let doc = parse_xml(xml).unwrap();
        assert_eq!(
            labels(doc.root_element(), &Theme::default()).unwrap(),
            ["First", "Last saved field 3"]
        );
    }
}
