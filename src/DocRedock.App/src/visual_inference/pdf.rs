use super::{
    project, Bounds, Connector, Drawing, Node, Point, VisualInferenceMode, MAX_LABEL_BYTES,
    MAX_OBJECTS,
};
use crate::{Block, Format};

pub(crate) enum PdfPath {
    Polyline {
        vertices: [(f64, f64); 4],
        count: usize,
        closed: bool,
        fill: bool,
        stroke: bool,
    },
    Partial,
}

pub(crate) struct PdfText {
    pub(crate) text: String,
    pub(crate) origin: (f64, f64),
    pub(crate) bounds: [f64; 4],
}

// An oriented polygon preserves containment for rotated and reflected diagrams.
fn inside_polygon(vertices: &[Point], point: Point) -> bool {
    let mut positive = false;
    let mut negative = false;
    for (&a, &b) in vertices.iter().zip(vertices.iter().cycle().skip(1)) {
        let ab = b.difference(a);
        let ap = point.difference(a);
        let cross = ab.x * ap.y - ab.y * ap.x;
        let tolerance = 0.01 * a.distance(b);
        positive |= cross > tolerance;
        negative |= cross < -tolerance;
    }
    !positive || !negative
}

pub(crate) fn pdf_diagram(
    paths: &[PdfPath],
    text: &[PdfText],
    mode: VisualInferenceMode,
) -> Option<Block> {
    if mode == VisualInferenceMode::NativeOnly {
        return None;
    }
    if paths.len() > MAX_OBJECTS {
        return Some(super::Diagram::diagnostic_only(
            "VisualInferenceResourceLimit",
        ));
    }
    if text.len() > MAX_OBJECTS {
        return paths
            .iter()
            .any(|path| matches!(path, PdfPath::Partial))
            .then(|| super::Diagram::diagnostic_only("VisualInferenceResourceLimit"));
    }
    let mut drawing = Drawing::default();
    let mut claimed = vec![false; text.len()];
    for path in paths {
        let PdfPath::Polyline {
            vertices,
            count,
            closed,
            fill,
            stroke,
        } = path
        else {
            drawing.partial = true;
            continue;
        };
        let points: Vec<_> = vertices[..*count]
            .iter()
            .copied()
            .map(Point::from)
            .collect();
        let Some(bounds) = Bounds::of(&points) else {
            continue;
        };
        if *closed && *count == 4 {
            let mut contents = String::new();
            for (index, label) in text.iter().enumerate() {
                if label.text.trim().is_empty()
                    || !inside_polygon(&points, Point::from(label.origin))
                {
                    continue;
                }
                if contents.len() + label.text.len() + 1 > MAX_LABEL_BYTES {
                    contents.clear();
                    break;
                }
                if !contents.is_empty() {
                    contents.push(' ');
                }
                contents.push_str(label.text.trim());
                claimed[index] = true;
            }
            if !contents.is_empty() {
                drawing.nodes.push(Node {
                    id: None,
                    bounds,
                    text: contents,
                    label_only: false,
                    rounded: false,
                });
            }
        } else if *closed && *count == 3 && *fill {
            drawing.detached_heads.push(bounds);
        } else if !closed && *stroke && *count >= 2 {
            let start = points[0];
            let end = points[points.len() - 1];
            drawing.connectors.push(Connector {
                start,
                end,
                source: None,
                target: None,
                head: false,
                tail: false,
                label: String::new(),
            });
        } else {
            drawing.partial = true;
        }
    }
    if drawing.nodes.is_empty()
        && !drawing.connectors.is_empty()
        && drawing.detached_heads.is_empty()
        && !text.is_empty()
        && !drawing.partial
    {
        return None;
    }
    for (label, claimed) in text.iter().zip(claimed) {
        let label_text = label.text.trim();
        if claimed || label_text.is_empty() || label_text.len() > MAX_LABEL_BYTES {
            continue;
        }
        let [x0, y0, x1, y1] = label.bounds;
        if let Some(bounds) = Bounds::of(&[Point::new(x0, y0), Point::new(x1, y1)]) {
            drawing.nodes.push(Node {
                id: None,
                bounds,
                text: label_text.to_owned(),
                label_only: true,
                rounded: false,
            });
        }
    }
    project(drawing, Format::Pdf, mode)
}

#[derive(Clone, Copy)]
struct GridLine {
    level: f64,
    start: f64,
    end: f64,
}

pub(crate) fn pdf_table(paths: &[PdfPath], text: &[PdfText]) -> Option<Vec<Vec<String>>> {
    if paths.len() > MAX_OBJECTS || text.is_empty() || text.len() > MAX_OBJECTS {
        return None;
    }
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    for path in paths {
        let PdfPath::Polyline {
            vertices,
            count: 2,
            closed: false,
            fill: false,
            stroke: true,
        } = path
        else {
            return None;
        };
        let [(x0, y0), (x1, y1), ..] = vertices;
        if (y0 - y1).abs() <= 0.05 && (x1 - x0).abs() > 1.0 {
            horizontal.push(GridLine {
                level: *y0,
                start: x0.min(*x1),
                end: x0.max(*x1),
            });
        } else if (x0 - x1).abs() <= 0.05 && (y1 - y0).abs() > 1.0 {
            vertical.push(GridLine {
                level: *x0,
                start: y0.min(*y1),
                end: y0.max(*y1),
            });
        } else {
            return None;
        }
    }
    for lines in [&mut horizontal, &mut vertical] {
        if lines.len() < 3 || lines.len() > 65 {
            return None;
        }
        lines.sort_by(|a, b| a.level.total_cmp(&b.level));
        if lines.windows(2).any(|w| w[1].level - w[0].level <= 1.0) {
            return None;
        }
    }
    let covers = |line: &GridLine, cross: &[GridLine]| {
        (line.start - cross[0].level).abs() <= 0.5
            && (line.end - cross[cross.len() - 1].level).abs() <= 0.5
    };
    if !horizontal.iter().all(|line| covers(line, &vertical))
        || !vertical.iter().all(|line| covers(line, &horizontal))
    {
        return None;
    }
    let locate = |value, lines: &[GridLine]| {
        let index = lines
            .partition_point(|line| line.level <= value)
            .checked_sub(1)?;
        (index + 1 < lines.len()).then_some(index)
    };
    let mut cells = vec![vec![String::new(); vertical.len() - 1]; horizontal.len() - 1];
    let row_count = cells.len();
    for label in text {
        let [left, bottom, right, top] = label.bounds;
        let column = locate((left + right) * 0.5, &vertical)?;
        let row = locate((bottom + top) * 0.5, &horizontal)?;
        let cell = &mut cells[row_count - row - 1][column];
        if !cell.is_empty() {
            cell.push(' ');
        }
        cell.push_str(label.text.trim());
    }
    Some(cells)
}
