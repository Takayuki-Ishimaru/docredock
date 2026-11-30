//! Recognize sequence diagrams from drawing objects in their shared canvas coordinates.

use super::{mermaid_text, segment_distance, Bounds, Point};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
};

const FRAME_KINDS: &[&str] = &[
    "alt", "opt", "loop", "par", "critical", "break", "ref", "neg", "assert", "seq", "strict",
    "ignore", "consider", "group", "option",
];

pub(super) struct Shape {
    pub(super) id: Option<String>,
    pub(super) bounds: Bounds,
    pub(super) text: String,
    pub(super) text_box: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Arrow {
    None,
    Filled,
    Open,
}

pub(super) struct Line<'a> {
    pub(super) id: Option<String>,
    pub(super) route: Vec<Point>,
    pub(super) dashed: bool,
    pub(super) head: Arrow,
    pub(super) tail: Arrow,
    pub(super) label: String,
    pub(super) native_endpoints: Option<(&'a str, &'a str)>,
}

impl Line<'_> {
    fn arrowed(&self) -> bool {
        self.head != Arrow::None || self.tail != Arrow::None
    }

    fn ends(&self) -> (Point, Point) {
        (self.route[0], self.route[self.route.len() - 1])
    }

    fn kind(&self) -> &'static str {
        let arrow = if self.tail == Arrow::None {
            self.head
        } else {
            self.tail
        };
        match (arrow, self.dashed) {
            (Arrow::Open, true) => "--)",
            (Arrow::Open, false) => "-)",
            (_, true) => "-->>",
            (_, false) => "->>",
        }
    }
}

pub(super) struct Recognition {
    pub(super) body: String,
    pub(super) consumed_text: Vec<String>,
    pub(super) unresolved: bool,
}

struct Participant {
    shape: usize,
    x: f64,
}

struct Layout {
    people: Vec<Participant>,
    min_gap: f64,
    header_height: f64,
    header_width: f64,
    header_bottom: f64,
}

impl Layout {
    fn column(&self, x: f64) -> Option<usize> {
        self.people
            .iter()
            .enumerate()
            .map(|(i, p)| (i, (p.x - x).abs()))
            .filter(|(_, distance)| *distance <= self.min_gap * 0.25)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    fn body_top(&self) -> f64 {
        self.header_bottom - self.header_height * 0.25
    }
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut values: Vec<_> = values.collect();
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(1.0)
}

fn lifelines(shapes: &[Shape], lines: &[Line]) -> Option<Layout> {
    let mut found = Vec::<Participant>::new();
    for line in lines.iter().filter(|line| !line.arrowed()) {
        let (a, b) = line.ends();
        let height = (a.y - b.y).abs();
        if height <= 0.0
            || line
                .route
                .iter()
                .any(|point| (point.x - a.x).abs() > height * 0.02)
        {
            continue;
        }
        let x = (a.x + b.x) / 2.0;
        let (top, bottom) = (a.y.min(b.y), a.y.max(b.y));
        let closest = shapes
            .iter()
            .enumerate()
            .filter_map(|(index, shape)| {
                let bounds = shape.bounds;
                let gap = (top - bounds.max.y).abs();
                (!shape.text.is_empty()
                    && bounds.min.x <= x
                    && x <= bounds.max.x
                    && bounds.height() > 0.0
                    && bounds.width() > 0.0
                    && top >= bounds.min.y
                    && gap <= bounds.height()
                    && bottom - bounds.max.y >= 2.0 * bounds.height())
                .then_some((index, gap))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((shape, _)) = closest else { continue };
        if !found.iter().any(|p| p.shape == shape) {
            found.push(Participant { shape, x });
        }
    }
    if found.len() < 2 {
        return None;
    }
    let row_height = (median(found.iter().map(|p| shapes[p.shape].bounds.height())) * 0.5).max(1.0);
    let row = |p: &Participant| (shapes[p.shape].bounds.min.y / row_height).round();
    found.sort_by(|a, b| row(a).total_cmp(&row(b)));
    let mut best = (0, 0);
    let mut start = 0;
    while start < found.len() {
        let end = start + found[start..].partition_point(|p| row(p) == row(&found[start]));
        if end - start > best.1 - best.0 {
            best = (start, end);
        }
        start = end;
    }
    let mut people: Vec<_> = found.drain(best.0..best.1).collect();
    if people.len() < 2 {
        return None;
    }
    people.sort_by(|a, b| a.x.total_cmp(&b.x));
    let min_gap = people
        .windows(2)
        .map(|pair| pair[1].x - pair[0].x)
        .fold(f64::INFINITY, f64::min);
    if min_gap <= 0.0 {
        return None;
    }
    Some(Layout {
        header_height: median(people.iter().map(|p| shapes[p.shape].bounds.height())),
        header_width: median(people.iter().map(|p| shapes[p.shape].bounds.width())),
        header_bottom: people
            .iter()
            .map(|p| shapes[p.shape].bounds.max.y)
            .fold(0.0, f64::max),
        people,
        min_gap,
    })
}

struct Message {
    line: usize,
    from: usize,
    to: usize,
    bounds: Bounds,
    y: f64,
    label: String,
}

fn messages(lines: &[Line], layout: &Layout) -> (Vec<Message>, usize) {
    let mut messages = Vec::new();
    let mut unmatched = 0;
    for (index, line) in lines.iter().enumerate().filter(|(_, line)| line.arrowed()) {
        let (a, b) = line.ends();
        let Some(from) = layout.column(a.x) else {
            unmatched += 1;
            continue;
        };
        let Some(to) = layout.column(b.x) else {
            unmatched += 1;
            continue;
        };
        let Some(bounds) = Bounds::of(&line.route) else {
            unmatched += 1;
            continue;
        };
        let horizontal = from != to && (a.y - b.y).abs() <= (a.x - b.x).abs() * 0.15;
        let self_loop = from == to
            && bounds.height() > 0.0
            && bounds.height() <= layout.header_height * 2.0
            && bounds.width() <= layout.min_gap * 0.8
            && b.y > a.y - 1.0;
        if !(horizontal || self_loop) || a.y.max(b.y) < layout.body_top() {
            unmatched += 1;
            continue;
        }
        let (from, to) = if line.head != Arrow::None && line.tail == Arrow::None {
            (to, from)
        } else {
            (from, to)
        };
        messages.push(Message {
            line: index,
            from,
            to,
            bounds,
            y: bounds.center().y,
            label: collapse(&line.label),
        });
    }
    messages.sort_by(|a, b| {
        a.y.total_cmp(&b.y)
            .then_with(|| lines[a.line].id.cmp(&lines[b.line].id))
            .then(a.line.cmp(&b.line))
    });
    (messages, unmatched)
}

fn keeps_native_connections(
    shapes: &[Shape],
    lines: &[Line],
    layout: &Layout,
    messages: &[Message],
) -> bool {
    let explicit = lines
        .iter()
        .filter(|line| line.native_endpoints.is_some())
        .count();
    if explicit == 0 {
        return true;
    }
    let mut aliases = HashMap::new();
    for id in shapes.iter().filter_map(|shape| shape.id.as_deref()) {
        aliases
            .entry(id)
            .and_modify(|unique| *unique = false)
            .or_insert(true);
    }
    let represented = messages
        .iter()
        .filter(|message| {
            let line = &lines[message.line];
            let Some((start, end)) = line.native_endpoints else {
                return false;
            };
            let expected = match (line.head != Arrow::None, line.tail != Arrow::None) {
                (true, true) => return false,
                (true, false) => [end, start],
                _ => [start, end],
            };
            let actual = [message.from, message.to]
                .map(|column| shapes[layout.people[column].shape].id.as_deref());
            actual == expected.map(Some)
                && expected
                    .iter()
                    .all(|alias| aliases.get(alias) == Some(&true))
        })
        .count();
    represented == explicit
}

struct Frame {
    bounds: Bounds,
    kind: &'static str,
    condition: String,
    branches: Vec<Branch>,
}

struct Branch {
    y: f64,
    condition: String,
}

fn area(bounds: Bounds) -> f64 {
    bounds.width() * bounds.height()
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn token(text: &str) -> (&str, &str) {
    let end = text
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '[' | '［' | ':'))
        .unwrap_or(text.len());
    (&text[..end], text[end..].trim_start_matches([' ', ':']))
}

fn guard(text: &str) -> String {
    let text = text.trim();
    text.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .or_else(|| {
            text.strip_prefix('［')
                .and_then(|inner| inner.strip_suffix('］'))
        })
        .unwrap_or(text)
        .trim()
        .to_owned()
}

fn branch_keyword(kind: &str) -> Option<&'static str> {
    match kind {
        "alt" => Some("else"),
        "par" => Some("and"),
        "critical" => Some("option"),
        _ => None,
    }
}

fn frame_boxes(
    shapes: &[Shape],
    lines: &[Line],
    layout: &Layout,
    messages: &[Message],
    used: &mut HashSet<usize>,
) -> Vec<Frame> {
    let mut frames = Vec::new();
    for shape in shapes.iter().filter(|shape| shape.text.is_empty()) {
        let bounds = shape.bounds;
        if bounds.width() < layout.min_gap * 0.5
            || bounds.height() < layout.header_height
            || bounds.min.y < layout.body_top()
        {
            continue;
        }
        let tolerance = (bounds.width() * 0.03).max(layout.min_gap * 0.05);
        if !messages.iter().any(|message| {
            bounds.min.y <= message.y
                && message.y <= bounds.max.y
                && message.bounds.min.x >= bounds.min.x - tolerance
                && message.bounds.max.x <= bounds.max.x + tolerance
        }) {
            continue;
        }
        let tab = shapes
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| {
                let b = candidate.bounds;
                if used.contains(&index)
                    || b.width() > bounds.width() * 0.6
                    || b.min.x < bounds.min.x - layout.min_gap * 0.1
                    || b.min.x > bounds.min.x + bounds.width() * 0.25
                    || b.min.y < bounds.min.y - b.height() * 0.5
                    || b.min.y > bounds.min.y + b.height()
                {
                    return None;
                }
                let (name, condition) = token(&candidate.text);
                let kind = FRAME_KINDS
                    .iter()
                    .copied()
                    .find(|kind| name.eq_ignore_ascii_case(kind))?;
                Some((
                    index,
                    kind,
                    guard(condition),
                    (b.min.y - bounds.min.y).abs(),
                ))
            })
            .min_by(|a, b| a.3.total_cmp(&b.3));
        let Some((tab, kind, mut condition, _)) = tab else {
            continue;
        };
        used.insert(tab);
        if condition.is_empty() {
            let b = shapes[tab].bounds;
            let separate = shapes
                .iter()
                .enumerate()
                .filter(|(index, shape)| {
                    let text = shape.bounds;
                    let overlap = text.max.y.min(b.max.y) - text.min.y.max(b.min.y);
                    let gap = text.min.x - b.max.x;
                    !used.contains(index)
                        && !shape.text.is_empty()
                        && overlap >= text.height().min(b.height()) * 0.4
                        && gap >= -b.width() * 0.25
                        && gap <= (b.width() * 2.0).max(layout.header_height * 3.0)
                        && !FRAME_KINDS
                            .iter()
                            .any(|kind| token(&shape.text).0.eq_ignore_ascii_case(kind))
                })
                .min_by(|a, b| a.1.bounds.min.x.total_cmp(&b.1.bounds.min.x));
            if let Some((index, other)) = separate {
                used.insert(index);
                condition = guard(&other.text);
            }
        }
        frames.push(Frame {
            bounds,
            kind,
            condition,
            branches: Vec::new(),
        });
    }
    // A divider is associated with its smallest enclosing branching frame.
    for line in lines.iter().filter(|line| !line.arrowed()) {
        let (a, b) = line.ends();
        let (left, right) = (a.x.min(b.x), a.x.max(b.x));
        if (a.y - b.y).abs() > (right - left) * 0.02 {
            continue;
        }
        let y = (a.y + b.y) * 0.5;
        let owner = frames
            .iter_mut()
            .filter(|frame| {
                let bounds = frame.bounds;
                let tolerance = (bounds.width() * 0.03).max(layout.min_gap * 0.05);
                branch_keyword(frame.kind).is_some()
                    && left >= bounds.min.x - tolerance
                    && right <= bounds.max.x + tolerance
                    && right - left >= bounds.width() * 0.9
                    && y > bounds.min.y + tolerance
                    && y < bounds.max.y - tolerance
            })
            .min_by(|a, b| area(a.bounds).total_cmp(&area(b.bounds)));
        let Some(frame) = owner else { continue };
        let nearest = shapes
            .iter()
            .enumerate()
            .filter_map(|(index, shape)| {
                let b = shape.bounds;
                let vertical = (b.min.y - y).max(y - b.max.y).max(0.0);
                (!used.contains(&index)
                    && !shape.text.is_empty()
                    && b.min.x >= left - layout.min_gap * 0.1
                    && b.min.x <= left + frame.bounds.width() * 0.3
                    && vertical <= b.height() * 0.75)
                    .then_some((
                        index,
                        (b.center().y - y).abs() + (b.min.x - left).abs() * 0.1,
                    ))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let condition = nearest.map_or_else(String::new, |(index, _)| {
            used.insert(index);
            let text = &shapes[index].text;
            let (first, rest) = token(text);
            guard(
                if first.eq_ignore_ascii_case(branch_keyword(frame.kind).unwrap_or("else")) {
                    rest
                } else {
                    text
                },
            )
        });
        frame.branches.push(Branch { y, condition });
    }
    frames.sort_by(|a, b| {
        a.bounds
            .min
            .y
            .total_cmp(&b.bounds.min.y)
            .then_with(|| b.bounds.height().total_cmp(&a.bounds.height()))
    });
    for frame in &mut frames {
        frame.branches.sort_by(|a, b| a.y.total_cmp(&b.y));
    }
    frames
}

fn distance_to_bounds(route: &[Point], bounds: Bounds) -> f64 {
    let corners = [
        bounds.min,
        Point::new(bounds.max.x, bounds.min.y),
        bounds.max,
        Point::new(bounds.min.x, bounds.max.y),
    ];
    let mut distance = f64::INFINITY;
    for pair in route.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if bounds.overlap(a, b, 0.0, 1.0).is_some() {
            return 0.0;
        }
        distance = distance.min(bounds.distance(a)).min(bounds.distance(b));
        if a != b {
            for corner in corners {
                distance = distance.min(segment_distance(corner, a, b).0);
            }
        }
    }
    distance
}

fn label_messages(
    shapes: &[Shape],
    lines: &[Line],
    layout: &Layout,
    messages: &mut [Message],
    used: &mut HashSet<usize>,
) {
    let mut choices = Vec::new();
    for (index, shape) in shapes.iter().enumerate().filter(|(index, shape)| {
        !used.contains(index) && !shape.text.is_empty() && shape.bounds.min.y >= layout.body_top()
    }) {
        let b = shape.bounds;
        let tolerance = (b.height() * 1.5).max(1.0);
        for (id, message) in messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.label.is_empty())
        {
            let center = b.center();
            let inside = center.x >= message.bounds.min.x - tolerance
                && center.x <= message.bounds.max.x + tolerance;
            if !inside
                && !(message.from == message.to && b.min.x >= message.bounds.min.x - tolerance)
            {
                continue;
            }
            let distance = distance_to_bounds(&lines[message.line].route, b);
            if distance <= tolerance {
                let quality = (1.0 - distance / tolerance * 0.8)
                    * if center.y <= message.y { 1.0 } else { 0.85 };
                choices.push((index, id, quality));
            }
        }
    }
    choices.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    for (index, id, _) in choices {
        if messages[id].label.is_empty() && used.insert(index) {
            messages[id].label = collapse(&shapes[index].text);
        }
    }
}

fn activation_events(shapes: &[Shape], layout: &Layout) -> Vec<(f64, usize, bool)> {
    let width = (layout.min_gap * 0.3).min(layout.header_width * 0.6);
    let mut events = Vec::new();
    for shape in shapes.iter().filter(|shape| shape.text.is_empty()) {
        let bounds = shape.bounds;
        if bounds.width() <= 0.0
            || bounds.width() > width
            || bounds.height() < bounds.width()
            || bounds.min.y < layout.body_top()
        {
            continue;
        }
        if let Some(column) = layout.column(bounds.center().x) {
            events.push((bounds.min.y, column, true));
            events.push((bounds.max.y, column, false));
        }
    }
    events.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.2.cmp(&a.2)).then(a.1.cmp(&b.1)));
    events
}

fn sequence_text(text: &str) -> String {
    // Escape semicolons before the other punctuation so Mermaid's statement delimiters stay literal.
    text.split(';')
        .map(mermaid_text)
        .collect::<Vec<_>>()
        .join("#59;")
}

fn line(output: &mut String, depth: usize, text: &str) {
    let _ = writeln!(output, "{:width$}{text}", "", width = (depth + 1) * 4);
}

fn condition(keyword: &str, text: &str) -> String {
    if text.is_empty() {
        keyword.to_owned()
    } else {
        format!("{keyword} {}", sequence_text(text))
    }
}

fn close_frame(output: &mut String, active: &mut Vec<(usize, usize)>, frames: &[Frame]) {
    let Some((index, next)) = active.pop() else {
        return;
    };
    let frame = &frames[index];
    if let Some(keyword) = branch_keyword(frame.kind) {
        for branch in &frame.branches[next..] {
            line(output, active.len(), &condition(keyword, &branch.condition));
        }
    }
    line(output, active.len(), "end");
}

fn render(
    shapes: &[Shape],
    lines: &[Line],
    layout: &Layout,
    messages: &[Message],
    frames: &[Frame],
    activations: &[(f64, usize, bool)],
    title: Option<&str>,
) -> String {
    let mut output = String::from("sequenceDiagram\n");
    if let Some(title) = title {
        line(&mut output, 0, &format!("title {}", sequence_text(title)));
    }
    for (index, participant) in layout.people.iter().enumerate() {
        line(
            &mut output,
            0,
            &format!(
                "participant P{} as {}",
                index + 1,
                sequence_text(&collapse(&shapes[participant.shape].text))
            ),
        );
    }
    let mut active = Vec::<(usize, usize)>::new();
    let mut next_frame = 0;
    let mut activation = 0;
    for message in messages {
        while active
            .last()
            .is_some_and(|&(index, _)| frames[index].bounds.max.y < message.y)
        {
            close_frame(&mut output, &mut active, frames);
        }
        while frames
            .get(next_frame)
            .is_some_and(|frame| frame.bounds.min.y <= message.y)
        {
            let frame = &frames[next_frame];
            let crosses = active
                .last()
                .is_some_and(|&(index, _)| frame.bounds.max.y > frames[index].bounds.max.y + 1.0);
            if crosses || frame.bounds.max.y < message.y {
                line(
                    &mut output,
                    active.len(),
                    &format!(
                        "Note over P1,P{}: {}",
                        layout.people.len(),
                        condition(frame.kind, &frame.condition)
                    ),
                );
            } else {
                line(
                    &mut output,
                    active.len(),
                    &condition(frame.kind, &frame.condition),
                );
                active.push((next_frame, 0));
            }
            next_frame += 1;
        }
        for (depth, (index, next_branch)) in active.iter_mut().enumerate() {
            let frame = &frames[*index];
            let Some(keyword) = branch_keyword(frame.kind) else {
                continue;
            };
            while let Some(branch) = frame
                .branches
                .get(*next_branch)
                .filter(|branch| branch.y <= message.y)
            {
                line(&mut output, depth, &condition(keyword, &branch.condition));
                *next_branch += 1;
            }
        }
        while let Some(&(_, column, enter)) = activations
            .get(activation)
            .filter(|event| event.0 < message.y)
        {
            line(
                &mut output,
                active.len(),
                &format!(
                    "{} P{}",
                    if enter { "activate" } else { "deactivate" },
                    column + 1
                ),
            );
            activation += 1;
        }
        line(
            &mut output,
            active.len(),
            &format!(
                "P{}{}P{}: {}",
                message.from + 1,
                lines[message.line].kind(),
                message.to + 1,
                sequence_text(&message.label)
            ),
        );
        while let Some(&(_, column, enter)) = activations
            .get(activation)
            .filter(|event| event.0 == message.y)
        {
            line(
                &mut output,
                active.len(),
                &format!(
                    "{} P{}",
                    if enter { "activate" } else { "deactivate" },
                    column + 1
                ),
            );
            activation += 1;
        }
    }
    while !active.is_empty() {
        close_frame(&mut output, &mut active, frames);
    }
    for &(_, column, enter) in &activations[activation..] {
        line(
            &mut output,
            0,
            &format!(
                "{} P{}",
                if enter { "activate" } else { "deactivate" },
                column + 1
            ),
        );
    }
    output
}

pub(super) fn recognize(shapes: &[Shape], lines: &[Line], excel: bool) -> Option<Recognition> {
    if shapes.len() < 2 || lines.len() < 5 || lines.iter().any(|line| line.route.len() < 2) {
        return None;
    }
    let layout = lifelines(shapes, lines)?;
    let (mut messages, unmatched) = messages(lines, &layout);
    if messages.len() < 3 || messages.len() * 5 < (messages.len() + unmatched) * 3 {
        return None;
    }
    if !keeps_native_connections(shapes, lines, &layout, &messages) {
        return None;
    }
    let mut used: HashSet<_> = layout.people.iter().map(|p| p.shape).collect();
    let frames = frame_boxes(shapes, lines, &layout, &messages, &mut used);
    // Swimlanes can have vertical center lines, but carry large labeled process
    // boxes on those lines. Real sequence lanes carry narrow bars and labels.
    let process_boxes = shapes
        .iter()
        .enumerate()
        .filter(|(index, shape)| {
            let b = shape.bounds;
            !used.contains(index)
                && !shape.text.is_empty()
                && !shape.text_box
                && b.min.y >= layout.body_top()
                && b.width() >= layout.header_width * 0.5
                && b.height() >= layout.header_height * 0.6
                && layout
                    .people
                    .iter()
                    .any(|p| (p.x - b.center().x).abs() <= b.width() * 0.25)
        })
        .take(2)
        .count();
    if process_boxes >= 2 {
        return None;
    }
    label_messages(shapes, lines, &layout, &mut messages, &mut used);
    let mut titles = shapes.iter().enumerate().filter(|(index, shape)| {
        !used.contains(index)
            && !shape.text.is_empty()
            && layout
                .people
                .iter()
                .all(|p| shape.bounds.max.y < shapes[p.shape].bounds.min.y)
    });
    let title = if excel {
        titles
            .next()
            .filter(|_| titles.next().is_none())
            .map(|(index, shape)| {
                used.insert(index);
                shape.text.as_str()
            })
    } else {
        None
    };
    let activations = if excel {
        activation_events(shapes, &layout)
    } else {
        Vec::new()
    };
    let body = render(
        shapes,
        lines,
        &layout,
        &messages,
        &frames,
        &activations,
        title,
    );
    let consumed_text = shapes
        .iter()
        .enumerate()
        .filter_map(|(index, shape)| {
            let id = shape.id.as_ref()?;
            if used.contains(&index)
                && shapes
                    .iter()
                    .filter(|shape| shape.id.as_ref() == Some(id))
                    .take(2)
                    .count()
                    == 1
            {
                Some(id.clone())
            } else {
                None
            }
        })
        .collect();
    Some(Recognition {
        body,
        consumed_text,
        unresolved: unmatched > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_frames_parallel_dividers_and_activations_follow_message_order() {
        let shape = |id: &str, text: &str, x, y, width, height| Shape {
            id: Some(id.to_owned()),
            text: text.to_owned(),
            bounds: Bounds {
                min: Point::new(x, y),
                max: Point::new(x + width, y + height),
            },
            text_box: false,
        };
        let connector = |label: &str, a: (f64, f64), b: (f64, f64), tail| Line {
            id: None,
            route: vec![a.into(), b.into()],
            head: Arrow::None,
            tail,
            dashed: false,
            label: label.into(),
            native_endpoints: None,
        };
        let shapes = [
            shape("client", "Client", 20.0, 10.0, 80.0, 30.0),
            shape("server", "Server", 140.0, 10.0, 80.0, 30.0),
            shape("outer", "", 10.0, 80.0, 220.0, 120.0),
            shape("outer-tab", "alt [found]", 10.0, 80.0, 58.0, 12.0),
            shape("loop", "", 15.0, 126.0, 210.0, 34.0),
            shape("loop-tab", "loop repeat", 16.0, 126.0, 62.0, 10.0),
            shape("else", "[missing]", 17.0, 165.0, 42.0, 11.0),
            shape("parallel", "", 10.0, 210.0, 220.0, 135.0),
            shape("parallel-tab", "par agents", 10.0, 210.0, 56.0, 12.0),
            shape("and", "and [audit]", 18.0, 270.0, 53.0, 11.0),
            shape("activation", "", 177.0, 100.0, 6.0, 45.0),
        ];
        let mut lines = vec![
            connector("", (60.0, 40.0), (60.0, 400.0), Arrow::None),
            connector("", (180.0, 40.0), (180.0, 400.0), Arrow::None),
            connector("start", (60.0, 65.0), (180.0, 65.0), Arrow::Filled),
            connector("lookup", (60.0, 100.0), (180.0, 100.0), Arrow::Filled),
            connector("", (10.0, 165.0), (230.0, 165.0), Arrow::None),
            connector("reply", (180.0, 181.0), (60.0, 181.0), Arrow::Filled),
            connector("queue", (60.0, 240.0), (180.0, 240.0), Arrow::Open),
            connector("", (10.0, 270.0), (230.0, 270.0), Arrow::None),
            connector("record", (180.0, 300.0), (60.0, 300.0), Arrow::Filled),
        ];
        let mut self_call = connector("check", (180.0, 140.0), (180.0, 150.0), Arrow::Filled);
        self_call.route.insert(1, Point::new(204.0, 140.0));
        self_call.route.insert(2, Point::new(204.0, 150.0));
        lines.push(self_call);
        let result = recognize(&shapes, &lines, true).unwrap();
        assert_eq!(
            result.body.lines().map(str::trim).collect::<Vec<_>>(),
            [
                "sequenceDiagram",
                "participant P1 as Client",
                "participant P2 as Server",
                "P1->>P2: start",
                "alt found",
                "P1->>P2: lookup",
                "activate P2",
                "loop repeat",
                "P2->>P2: check",
                "deactivate P2",
                "end",
                "else missing",
                "P2->>P1: reply",
                "end",
                "par agents",
                "P1-)P2: queue",
                "and audit",
                "P2->>P1: record",
                "end",
            ]
        );
        assert!(!result.unresolved);
        assert!(result.consumed_text.iter().any(|id| id == "outer-tab"));
    }
}
