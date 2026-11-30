//! Renders a bounded subset of Mermaid `sequenceDiagram` to inert SVG.

const MAX_LINES: usize = 200;
const MAX_PARTICIPANTS: usize = 24;
const MAX_TEXT_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 64;
const MAX_OUTPUT_PIXELS: u64 = 16_000_000;

const PARTICIPANT_WIDTH: u32 = 170;
const ROW_HEIGHT: u32 = 56;
const NOTE_HEIGHT: u32 = 44;
const HEADER_HEIGHT: u32 = 96;
const FOOTER_HEIGHT: u32 = 28;
const MARGIN: u32 = 24;
const NOTE_WIDTH: u32 = 130;
const SIDE_GUTTER: u32 = NOTE_WIDTH + 24;
const TEXT_SIZE: u32 = 13;

mod notation;
mod zenuml;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ParticipantKind {
    #[default]
    Default,
    Actor,
    Boundary,
    Control,
    Entity,
    Database,
    Collections,
    Queue,
    External,
}

struct Participant {
    id: String,
    label: String,
    kind: ParticipantKind,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Head {
    #[default]
    None,
    Block,
    Open,
    Cross,
    HalfTop,
    HalfBottom,
    StickTop,
    StickBottom,
}

#[derive(Clone, Copy, Default)]
struct Arrow {
    dashed: bool,
    start: Head,
    end: Head,
    central: [bool; 2],
}

enum Event {
    Message {
        from: usize,
        to: usize,
        arrow: Arrow,
        text: String,
        kind: &'static str,
    },
    Note {
        anchors: Vec<usize>,
        side: Option<(usize, bool)>,
        text: String,
    },
    FragmentGap,
}

struct Fragment {
    first: usize,
    last: usize,
    depth: usize,
    kind: &'static str,
    label: String,
    comment: Option<String>,
    tint: Option<String>,
    dividers: Vec<(usize, String)>,
}

struct Activation {
    participant: usize,
    first: usize,
    last: usize,
    depth: usize,
}

struct ParticipantBox {
    first: usize,
    last: usize,
    label: String,
    fill: String,
}

struct Numbering {
    message_numbers: Vec<Option<f64>>,
}

struct Decorations<'a> {
    kind: &'static str,
    fragments: &'a [Fragment],
    activations: &'a [Activation],
    boxes: &'a [ParticipantBox],
    destroyed: &'a [(usize, usize)],
    access_title: &'a str,
    access_description: &'a str,
}

struct Layout {
    width: u32,
    height: u32,
    left_gutter: u32,
    row_y: Vec<u32>,
    header_shift: u32,
}

fn is_valid_text_char(c: char) -> bool {
    !matches!(c,
        '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'
        | '\u{fffe}' | '\u{ffff}')
}

fn validate_source(source: &str) -> Result<(), &'static str> {
    if source.chars().count() > 60_000 {
        return Err("mermaid source is too large");
    }
    if source.contains('\r') {
        return Err("carriage returns are not supported in mermaid sources");
    }
    if !source.chars().all(is_valid_text_char) {
        return Err("mermaid source contains invalid control characters");
    }
    Ok(())
}

fn check_text_len(text: &str, max: usize) -> Result<(), &'static str> {
    if text.is_empty() || text.chars().count() > max {
        return Err("mermaid label is empty or too long");
    }
    Ok(())
}

fn split_name_and_alias(rest: &str) -> Result<(&str, Option<&str>), &'static str> {
    let mut words = rest.split_whitespace();
    let id = words
        .next()
        .ok_or("participant declaration is missing a name")?;
    if id.chars().any(|c| matches!(c, ':' | ';' | ',' | '(' | ')')) {
        return Err("participant name contains unsupported characters");
    }
    match words.next() {
        None => Ok((id, None)),
        Some("as") => {
            let alias = rest
                .rsplit_once(" as ")
                .or_else(|| rest.split_once("as "))
                .map(|(_, alias)| alias.trim_end());
            match alias {
                Some(alias) if !alias.is_empty() && alias.split_whitespace().count() <= 8 => {
                    Ok((id, Some(alias)))
                }
                _ => Err("participant alias is empty or too long"),
            }
        }
        Some(_) => Err("unsupported participant declaration"),
    }
}

fn caption(text: &str, maximum: usize) -> Result<String, &'static str> {
    check_text_len(text, maximum)?;
    let text = text
        .replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n");
    if text.split('\n').count() > 6 || text.trim().is_empty() {
        return Err("Invalid Mermaid multiline sequence label");
    }
    Ok(text)
}

fn extra_lines(text: &str) -> u32 {
    text.bytes().filter(|&c| c == b'\n').count() as u32 * 16
}

fn compute_layout(
    participants: &[Participant],
    events: &[Event],
    has_boxes: bool,
) -> Result<Layout, &'static str> {
    let left_gutter = if events.iter().any(|e| {
        matches!(
            e,
            Event::Note {
                side: Some((_, false)),
                ..
            }
        )
    }) {
        SIDE_GUTTER
    } else {
        0
    };
    let right_gutter = if events.iter().any(|e| {
        matches!(
            e,
            Event::Note {
                side: Some((_, true)),
                ..
            }
        )
    }) {
        SIDE_GUTTER
    } else {
        0
    };
    let width =
        left_gutter + right_gutter + participants.len() as u32 * PARTICIPANT_WIDTH + 2 * MARGIN;
    let mut row_y = Vec::with_capacity(events.len());
    let header_shift = if has_boxes { 26 } else { 0 };
    let header_extra = participants
        .iter()
        .map(|p| extra_lines(&p.label))
        .max()
        .unwrap_or(0);
    let mut y = HEADER_HEIGHT + header_shift + header_extra;
    for event in events {
        y += match event {
            Event::Message { text, .. } => ROW_HEIGHT + extra_lines(text),
            Event::Note { text, .. } => NOTE_HEIGHT + extra_lines(text),
            Event::FragmentGap => 28,
        };
        row_y.push(y);
    }
    let height = y + FOOTER_HEIGHT;
    if u64::from(width) * u64::from(height) > MAX_OUTPUT_PIXELS {
        return Err("mermaid diagram output area is too large");
    }
    Ok(Layout {
        width,
        height,
        left_gutter,
        row_y,
        header_shift,
    })
}

fn escape_xml(output: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ => output.push(c),
        }
    }
}

fn truncate(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Emits a text element, keeping the full text in a title child when the caption is shortened.
fn text_element(
    output: &mut String,
    x: u32,
    y: u32,
    anchor: &str,
    fill: &str,
    full: &str,
    max_chars: usize,
) {
    output.push_str(&format!(
        "<text x=\"{x}\" y=\"{y}\" text-anchor=\"{anchor}\" font-size=\"{TEXT_SIZE}\" fill=\"{fill}\">"
    ));
    if full
        .split('\n')
        .any(|line| line.chars().count() > max_chars)
    {
        let mut escaped_full = String::new();
        escape_xml(&mut escaped_full, full);
        output.push_str(&format!("<title>{escaped_full}</title>"));
    }
    if full.contains('\n') {
        for (index, line) in full.split('\n').enumerate() {
            output.push_str(&format!(r#"<tspan x="{x}" y="{}">"#, y + 16 * index as u32));
            escape_xml(output, truncate(line, max_chars));
            output.push_str("</tspan>");
        }
    } else {
        escape_xml(output, truncate(full, max_chars));
    }
    output.push_str("</text>");
}

fn center_x(layout: &Layout, index: usize) -> u32 {
    layout.left_gutter + MARGIN + PARTICIPANT_WIDTH / 2 + index as u32 * PARTICIPANT_WIDTH
}

fn clamp_x(value: i64, width: u32) -> u32 {
    value.clamp(4, i64::from(width) - 4) as u32
}

fn text_width(text: &str) -> u32 {
    text.split('\n')
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0) as u32
        * (TEXT_SIZE * 3 / 5)
}

const MARKERS: &[(Head, &str, &str, bool)] = &[
    (Head::Block, "block", "M0 0L8 4L0 8Z", true),
    (Head::Open, "open", "M0 0L8 4L0 8", false),
    (Head::Cross, "cross", "M1 1L7 7M1 7L7 1", false),
    (Head::HalfTop, "half-top", "M0 0L8 4H0Z", true),
    (Head::HalfBottom, "half-bottom", "M0 8L8 4H0Z", true),
    (Head::StickTop, "stick-top", "M0 0L8 4", false),
    (Head::StickBottom, "stick-bottom", "M0 8L8 4", false),
];

fn marker_name(head: Head) -> Option<&'static str> {
    MARKERS
        .iter()
        .find(|(kind, _, _, _)| *kind == head)
        .map(|(_, name, _, _)| *name)
}

fn arrow_attributes(arrow: Arrow) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    if arrow.dashed {
        out.push_str(r#" stroke-dasharray="6 4""#);
    }
    for (attribute, head) in [("marker-start", arrow.start), ("marker-end", arrow.end)] {
        if let Some(marker) = marker_name(head) {
            write!(out, r#" {attribute}="url(#head-{marker})""#).unwrap();
        }
    }
    out
}

fn number(value: f64) -> String {
    let rounded = format!("{value:.10}");
    rounded
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn build_svg(
    participants: &[Participant],
    events: &[Event],
    layout: &Layout,
    numbering: Option<&Numbering>,
    decorations: Decorations<'_>,
) -> String {
    use std::fmt::Write;

    let mut svg = String::new();
    let Decorations {
        kind,
        fragments,
        activations,
        boxes,
        destroyed,
        access_title,
        access_description,
    } = decorations;
    let (width, height) = (layout.width, layout.height);
    write!(svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" font-family="sans-serif" data-mermaid-kind="{kind}">"#).unwrap();
    for (element, label) in [("title", access_title), ("desc", access_description)] {
        if !label.is_empty() {
            write!(svg, "<{element}>").unwrap();
            escape_xml(&mut svg, label);
            write!(svg, "</{element}>").unwrap();
        }
    }
    svg.push_str("<defs>");
    for &(_, name, path, solid) in MARKERS {
        let paint = if solid {
            r##"fill="#33415e""##
        } else {
            r##"fill="none" stroke="#33415e""##
        };
        let edge = if name == "cross" { 4 } else { 8 };
        write!(svg, r#"<marker id="head-{name}" markerWidth="10" markerHeight="10" refX="{edge}" refY="4" orient="auto-start-reverse" markerUnits="userSpaceOnUse"><path d="{path}" {paint}/></marker>"#).unwrap();
    }
    svg.push_str("</defs>");
    svg.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>",
        layout.width, layout.height
    ));
    for group in boxes {
        let start = center_x(layout, group.first) - (PARTICIPANT_WIDTH / 2 - 5);
        let end = center_x(layout, group.last) + (PARTICIPANT_WIDTH / 2 - 5);
        let length = layout.height.saturating_sub(24);
        write!(svg, r##"<g data-participant-box="true"><rect x="{start}" y="12" width="{}" height="{length}" rx="5" fill="{}" stroke="#94a3b8"/>"##,
            end - start, group.fill).unwrap();
        if !group.label.is_empty() {
            text_element(
                &mut svg,
                (start + end) / 2,
                30,
                "middle",
                "#1c2333",
                &group.label,
                60,
            );
        }
        svg.push_str("</g>");
    }
    for fragment in fragments {
        let x = 10 + fragment.depth as u32 * 9;
        let top = layout.row_y[fragment.first] - 14;
        let bottom = layout.row_y[fragment.last] + 17 - fragment.depth as u32;
        if let Some(comment) = &fragment.comment {
            svg.push_str(r#"<g data-fragment-comment="true">"#);
            text_element(&mut svg, x + 8, top - 6, "start", "#475569", comment, 60);
            svg.push_str("</g>");
        }
        let fill = fragment.tint.as_deref().unwrap_or("#f4f7fc");
        let opacity = if fragment.tint.is_some() { "1" } else { "0.48" };
        let span = width.saturating_sub(x * 2);
        write!(svg, r##"<g data-fragment="{}"><rect x="{x}" y="{top}" width="{span}" height="{}" rx="3" fill="{fill}" fill-opacity="{opacity}" stroke="#94a3b8"/>"##,
            fragment.kind, bottom.saturating_sub(top)).unwrap();
        if !fragment.label.is_empty() {
            text_element(
                &mut svg,
                x + 8,
                top + 15,
                "start",
                "#1c2333",
                &fragment.label,
                60,
            );
        }
        for (row, label) in &fragment.dividers {
            let baseline = layout.row_y[*row] - 2;
            write!(svg, r##"<g data-sequence-divider="true"><path d="M{x} {}h{span}" fill="none" stroke="#94a3b8" stroke-dasharray="5 3"/>"##, baseline - 16).unwrap();
            text_element(&mut svg, x + 8, baseline, "start", "#1c2333", label, 60);
            svg.push_str("</g>");
        }
        svg.push_str("</g>");
    }

    let box_width = PARTICIPANT_WIDTH - 24;
    let mut created = vec![None; participants.len()];
    for (index, event) in events.iter().enumerate() {
        if let Event::Message {
            kind: "create", to, ..
        } = event
        {
            created[*to] = Some(layout.row_y[index]);
        }
    }
    for (index, participant) in participants.iter().enumerate() {
        let cx = center_x(layout, index);
        let box_top = created[index].map_or(MARGIN + layout.header_shift, |y| y - 14);
        let x = clamp_x(
            i64::from(center_x(layout, index)) - i64::from(box_width / 2),
            layout.width,
        );
        let appearance = match participant.kind {
            ParticipantKind::Actor => "actor",
            ParticipantKind::Boundary => "boundary",
            ParticipantKind::Control => "control",
            ParticipantKind::Entity => "entity",
            ParticipantKind::Database => "database",
            ParticipantKind::Collections => "collections",
            ParticipantKind::Queue => "queue",
            ParticipantKind::External => "external",
            ParticipantKind::Default => "participant",
        };
        write!(svg, r#"<g data-participant=""#).unwrap();
        escape_xml(&mut svg, &participant.id);
        write!(svg, r#"" data-role="{appearance}">"#).unwrap();
        let label_extra = extra_lines(&participant.label);
        match participant.kind {
            ParticipantKind::Default => write!(svg, r##"<rect x="{x}" y="{box_top}" width="{box_width}" height="{}" rx="3" fill="#eef2f8" stroke="#5a6b8c"/>"##, 30 + label_extra).unwrap(),
            ParticipantKind::Actor => {
                write!(svg, r##"<circle cx="{cx}" cy="{}" r="5" fill="#eef2f8" stroke="#5a6b8c"/><path d="M{cx} {}v9m-8 -5h16m-8 5l-5 5m5 -5l5 5" fill="none" stroke="#5a6b8c"/>"##, box_top + 1, box_top + 6).unwrap();
            }
            ParticipantKind::Database => {
                write!(svg, r##"<path d="M{} {}v15a15 5 0 0 0 30 0v-15Z" fill="#eef2f8" stroke="#5a6b8c"/><ellipse cx="{cx}" cy="{}" rx="15" ry="5" fill="#eef2f8" stroke="#5a6b8c"/>"##, cx - 15, box_top - 4, box_top - 4).unwrap();
            }
            ParticipantKind::Boundary | ParticipantKind::Control | ParticipantKind::Entity => {
                let cy = box_top + 2;
                write!(svg, r##"<circle cx="{cx}" cy="{cy}" r="8" fill="#eef2f8" stroke="#5a6b8c"/>"##).unwrap();
                let detail = match participant.kind {
                    ParticipantKind::Boundary => format!("M{} {cy}h7 M{} {}v14", cx - 15, cx - 15, cy - 7),
                    ParticipantKind::Control => format!("M{} {}l5 -5 l5 5", cx - 4, cy - 8),
                    _ => format!("M{} {}h16", cx - 8, cy + 9),
                };
                write!(svg, r##"<path d="{detail}" fill="none" stroke="#5a6b8c"/>"##).unwrap();
            }
            ParticipantKind::Collections => {
                write!(svg, r##"<path d="M{} {}h30v16h-30Z M{} {box_top}h30v16h-30Z" fill="#eef2f8" stroke="#5a6b8c"/>"##,
                    cx-12, box_top-8, cx-16).unwrap();
            }
            ParticipantKind::Queue => {
                write!(svg, r##"<path d="M{} {}h26a5 9 0 0 1 0 18h-26Z" fill="#eef2f8" stroke="#5a6b8c"/><ellipse cx="{}" cy="{}" rx="5" ry="9" fill="#eef2f8" stroke="#5a6b8c"/>"##,
                    cx - 13, box_top - 8, cx - 13, box_top + 1).unwrap();
            }
            ParticipantKind::External => {}
        }
        text_element(
            &mut svg,
            center_x(layout, index),
            box_top
                + if participant.kind == ParticipantKind::Actor {
                    31
                } else {
                    20
                },
            "middle",
            "#1c2333",
            &participant.label,
            18,
        );
        let line_top = box_top
            + label_extra
            + if participant.kind == ParticipantKind::Actor {
                36
            } else {
                30
            };
        if participant.kind != ParticipantKind::External {
            let destruction = destroyed
                .iter()
                .find(|&&(who, _)| who == index)
                .map(|&(_, row)| layout.row_y[row]);
            let end = destruction.unwrap_or(layout.height - FOOTER_HEIGHT);
            if end > line_top {
                write!(svg, r##"<line x1="{cx}" y1="{line_top}" x2="{cx}" y2="{end}" stroke="#9aa5b8" stroke-dasharray="3 3"/>"##).unwrap();
            }
            if let Some(end) = destruction {
                write!(svg, r##"<path data-destruction="true" d="M{} {}l12 12m0 -12l-12 12" fill="none" stroke="#b91c1c" stroke-width="2"/>"##,
                    cx - 6, end - 6).unwrap();
            }
        }
        svg.push_str("</g>");
    }
    let mut activation_order: Vec<_> = activations.iter().collect();
    activation_order
        .sort_by_key(|activation| (activation.participant, activation.depth, activation.first));
    for activation in activation_order {
        let x = center_x(layout, activation.participant) - 5 + activation.depth as u32 * 3;
        let top = layout.row_y[activation.first];
        let bottom = layout.row_y[activation.last] + 18;
        write!(svg, r##"<rect data-activation="{}" data-activation-depth="{}" x="{x}" y="{top}" width="10" height="{}" fill="#dbeafe" stroke="#64748b"/>"##,
            activation.participant, activation.depth, bottom - top).unwrap();
    }

    let mut message_number = 0;
    for (row, event) in events.iter().enumerate() {
        let y = layout.row_y[row];
        match event {
            Event::Message {
                from,
                to,
                arrow,
                text,
                kind,
            } => {
                let numbered = numbering
                    .and_then(|numbering| numbering.message_numbers.get(message_number))
                    .copied()
                    .flatten();
                message_number += 1;
                let stroke = arrow_attributes(*arrow);
                write!(svg, r#"<g data-message="{kind}" data-from=""#).unwrap();
                escape_xml(&mut svg, &participants[*from].id);
                svg.push_str(r#"" data-to=""#);
                escape_xml(&mut svg, &participants[*to].id);
                svg.push_str(r#"">"#);
                let from_x = center_x(layout, *from);
                let to_center = center_x(layout, *to);
                let mut to_x = to_center;
                if from == to {
                    let x = center_x(layout, *from);
                    let hook = 46;
                    svg.push_str(&format!(
                        "<path d=\"M {x} {y} h {hook} v 20 h -{hook}\" fill=\"none\" stroke=\"#33415e\"{stroke}/>"
                    ));
                } else {
                    if *kind == "create" {
                        if from_x < to_x {
                            to_x -= box_width / 2;
                        } else {
                            to_x += box_width / 2;
                        }
                    }
                    svg.push_str(&format!(
                        "<line x1=\"{from_x}\" y1=\"{y}\" x2=\"{to_x}\" y2=\"{y}\" stroke=\"#33415e\"{stroke}/>"
                    ));
                }
                for (index, (active, x)) in
                    arrow.central.into_iter().zip([from_x, to_x]).enumerate()
                {
                    if active {
                        let cy = if index == 1 && from == to { y + 20 } else { y };
                        write!(svg, r##"<circle data-central="{}" cx="{x}" cy="{cy}" r="4" fill="white" stroke="#33415e"/>"##,
                            if index == 0 { "from" } else { "to" }).unwrap();
                    }
                }
                if !text.is_empty() {
                    let full = if let Some(sequence_number) = numbered {
                        format!("{}: {text}", number(sequence_number))
                    } else {
                        text.clone()
                    };
                    let mid = (from_x + to_center) / 2;
                    let half = text_width(&full).min(40 * (TEXT_SIZE * 3 / 5)) / 2;
                    let x = if i64::from(half) * 2 + 16 >= i64::from(layout.width) {
                        layout.width / 2
                    } else {
                        clamp_x(
                            i64::from(mid).clamp(
                                i64::from(half) + 8,
                                i64::from(layout.width) - i64::from(half) - 8,
                            ),
                            layout.width,
                        )
                    };
                    text_element(
                        &mut svg,
                        x,
                        y - 8 - extra_lines(&full),
                        "middle",
                        "#1c2333",
                        &full,
                        40,
                    );
                }
                svg.push_str("</g>");
            }
            Event::Note {
                anchors,
                side,
                text,
            } => {
                let (x, width) = match side {
                    Some((anchor, right)) => {
                        let center = center_x(layout, *anchor);
                        if *right {
                            (center + PARTICIPANT_WIDTH / 2 + 8, NOTE_WIDTH)
                        } else {
                            (center - PARTICIPANT_WIDTH / 2 - NOTE_WIDTH - 8, NOTE_WIDTH)
                        }
                    }
                    None => {
                        let a = center_x(layout, anchors[0]);
                        let b = center_x(layout, *anchors.last().unwrap());
                        (
                            a.min(b).saturating_sub(10),
                            a.max(b) - a.min(b) + PARTICIPANT_WIDTH - 16,
                        )
                    }
                };
                let x = clamp_x(i64::from(x), layout.width);
                let width = width.min(layout.width.saturating_sub(x + 4)).max(8);
                let height = NOTE_HEIGHT + extra_lines(text);
                let top = y - height + 6;
                svg.push_str(&format!(
                    "<path d=\"M {x} {top} h {width} v {} h -{width} z\" fill=\"#fff8dd\" stroke=\"#b8a24a\"/>",
                    height - 16
                ));
                text_element(
                    &mut svg,
                    clamp_x(i64::from(x) + i64::from(width) / 2, layout.width),
                    top + 20,
                    "middle",
                    "#4a3f14",
                    text,
                    28,
                );
            }
            Event::FragmentGap => {}
        }
    }
    svg.push_str("</svg>");
    svg
}

#[cfg(test)]
mod autonumber_tests {
    use super::*;

    fn render_svg(source: &str) -> String {
        render(source).unwrap().svg
    }

    #[test]
    fn autonumber_renders_message_labels_anywhere() {
        let svg = render_svg("sequenceDiagram\nA->>B: first\nautonumber 4 0.5\nB->>A: second");
        assert!(svg.contains("4: second"));
    }

    #[test]
    fn autonumber_off_resume_and_change_controls_message_labels() {
        let svg = render_svg("sequenceDiagram\nautonumber 3 2\nA->>B: one\nautonumber off\nB->>A: hidden\nautonumber\nA->>B: resumed\nautonumber -1\nB->>A: reset");
        assert!(svg.contains("3: one"));
        assert!(svg.contains("7: resumed"));
        assert!(svg.contains("-1: reset"));
        assert!(svg.contains(">hidden</tspan>") || svg.contains(">hidden</text>"));
    }

    #[test]
    fn autonumber_toggles_do_not_add_layout_rows() {
        let plain = render_svg("sequenceDiagram\nA->>B: one\nB->>A: two");
        let toggled =
            render_svg("sequenceDiagram\nautonumber\nA->>B: one\nautonumber off\nB->>A: two");
        let height = |svg: &str| {
            svg.split("height=\"")
                .nth(1)
                .unwrap()
                .split('\"')
                .next()
                .unwrap()
                .parse::<u32>()
                .unwrap()
        };
        assert_eq!(height(&plain), height(&toggled));
    }
}

/// Renders a bounded `sequenceDiagram` subset into a self-contained SVG diagram.
pub(super) fn render(source: &str) -> Result<super::Diagram, &'static str> {
    validate_source(source)?;
    let parsed = notation::parse(source)?;
    let layout = compute_layout(
        &parsed.participants,
        &parsed.events,
        !parsed.boxes.is_empty(),
    )?;
    let svg = build_svg(
        &parsed.participants,
        &parsed.events,
        &layout,
        parsed.numbering.as_ref(),
        Decorations {
            kind: "sequence",
            fragments: &parsed.fragments,
            activations: &parsed.activations,
            boxes: &parsed.boxes,
            destroyed: &parsed.destroyed,
            access_title: &parsed.access_title,
            access_description: &parsed.access_description,
        },
    );
    if svg.len() as u64 > MAX_OUTPUT_PIXELS {
        return Err("mermaid diagram output is too large");
    }
    let diagram = super::Diagram {
        svg,
        width: layout.width,
        height: layout.height,
    };
    super::titled(diagram, &parsed.title)
}

pub(super) fn render_zenuml(source: &str) -> Result<super::Diagram, &'static str> {
    zenuml::render(source)
}
