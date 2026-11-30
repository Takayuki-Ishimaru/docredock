use std::{borrow::Cow, collections::BTreeMap, fmt::Write};

use super::{escape, graph, Diagram};

type Result<T> = std::result::Result<T, &'static str>;
const ITEM_LIMIT: usize = 160;
const DEPTH_LIMIT: usize = 12;

struct Line<'a> {
    title: Cow<'a, str>,
    description: &'a str,
    icon: Option<&'a str>,
    highlight: bool,
    directory: bool,
    parent: Option<usize>,
    depth: usize,
}

fn caption(value: &str) -> Result<(Cow<'_, str>, &str)> {
    if let Some(quoted) = value.strip_prefix('"') {
        let mut title = String::new();
        let mut characters = quoted.char_indices();
        while let Some((index, character)) = characters.next() {
            match character {
                '"' => return Ok((Cow::Owned(title), quoted[index + 1..].trim_start())),
                '\\' => match characters.next() {
                    Some((_, c @ ('"' | '\\'))) => title.push(c),
                    _ => return Err("Unsupported Mermaid tree label escape"),
                },
                _ => title.push(character),
            }
        }
        return Err("Unterminated Mermaid tree label quotation");
    }
    let end = [" :::", " icon(", " ##"]
        .into_iter()
        .filter_map(|delim| value.find(delim))
        .min()
        .unwrap_or(value.len());
    let (title, suffix) = value.split_at(end);
    Ok((Cow::Borrowed(title.trim_end()), suffix.trim_start()))
}

fn parse_line(
    text: &str,
    parent: Option<usize>,
    depth: usize,
    decorated: bool,
) -> Result<Line<'_>> {
    if depth > DEPTH_LIMIT {
        return Err("Mermaid hierarchy exceeds nesting limit");
    }
    let (mut title, mut suffix) = if decorated {
        caption(text)?
    } else {
        (Cow::Borrowed(text), "")
    };
    let directory = decorated && (title.ends_with('/') || suffix.starts_with('/'));
    if directory {
        if suffix.starts_with('/') {
            suffix = suffix[1..].trim_start();
        }
        if title.ends_with('/') {
            title = match title {
                Cow::Borrowed(title) => Cow::Borrowed(title.trim_end_matches('/')),
                Cow::Owned(mut title) => {
                    title.pop();
                    Cow::Owned(title)
                }
            };
        }
    }
    if title.trim().is_empty() || title.chars().count() > 240 {
        return Err("Empty or oversized Mermaid hierarchy label");
    }
    let mut icon = None;
    let mut highlight = false;
    let mut description = "";
    while !suffix.is_empty() {
        if let Some(rest) = suffix.strip_prefix(":::highlight") {
            if highlight || !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                return Err("Unsupported Mermaid tree class name");
            }
            highlight = true;
            suffix = rest.trim_start();
        } else if let Some(rest) = suffix.strip_prefix("icon(") {
            let (key, tail) = rest
                .split_once(')')
                .ok_or("Unterminated Mermaid tree icon")?;
            if icon.is_some()
                || key.is_empty()
                || key.len() > 70
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
            {
                return Err("Invalid Mermaid tree icon");
            }
            icon = Some(key);
            suffix = tail.trim_start();
        } else if let Some(rest) = suffix.strip_prefix("##") {
            description = rest.trim();
            if description.is_empty() || description.chars().count() > 240 {
                return Err("Invalid Mermaid tree description");
            }
            break;
        } else {
            return Err("Unsupported Mermaid tree annotation");
        }
    }
    Ok(Line {
        title,
        description,
        icon,
        highlight,
        directory,
        parent,
        depth,
    })
}

fn useful(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.starts_with("%%")
}

fn indentation(line: &str) -> usize {
    line.chars()
        .take_while(|&c| c == ' ' || c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn box_entry(mut line: &str) -> Option<(usize, &str)> {
    let mut depth = 0;
    while let Some(rest) = ["│   ", "┃   ", "    ", "\t"]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix))
    {
        depth += 1;
        line = rest;
    }
    ["├──", "└──", "┣━━", "┗━━"].into_iter().find_map(|branch| {
        line.strip_prefix(branch)
            .map(|tail| (depth, tail.trim_start()))
    })
}

fn lines<'a>(body: impl Iterator<Item = &'a str>, decorated: bool) -> Result<Vec<Line<'a>>> {
    let mut raw: Vec<_> = body
        .filter(|line| useful(line))
        .take(ITEM_LIMIT + 1)
        .collect();
    if raw.is_empty() || raw.len() > ITEM_LIMIT {
        return Err("Empty or oversized Mermaid hierarchy");
    }
    let common_spaces = raw
        .iter()
        .map(|line| line.bytes().take_while(|&c| c == b' ').count())
        .min()
        .unwrap_or(0);
    for line in &mut raw {
        *line = &line[common_spaces..];
    }
    let box_mode = decorated && raw.iter().any(|line| box_entry(line).is_some());
    let has_root = box_mode && box_entry(raw[0]).is_none();
    let mut nodes = Vec::new();
    let mut parents: Vec<(usize, usize)> = Vec::new();
    for (index, line) in raw.into_iter().enumerate() {
        let (indent, name) = if box_mode {
            if index == 0 && has_root {
                (0, line.trim())
            } else {
                let (indent, name) =
                    box_entry(line).ok_or("Invalid Mermaid box-drawing tree branch")?;
                (indent + usize::from(has_root), name.trim_end())
            }
        } else {
            (indentation(line), line.trim())
        };
        while parents.last().is_some_and(|&(prior, _)| prior >= indent) {
            parents.pop();
        }
        if box_mode && parents.len() != indent {
            return Err("Mermaid box-drawing tree skips a parent level");
        }
        let parent = parents.last().map(|&(_, index)| index);
        nodes.push(parse_line(name, parent, parents.len(), decorated)?);
        parents.push((indent, index));
    }
    Ok(nodes)
}

fn measure(text: &str) -> f64 {
    text.chars()
        .map(|character| if character.is_ascii() { 1 } else { 2 })
        .sum::<usize>() as f64
        * 8.0
}

fn text(out: &mut String, x: f64, y: f64, text: &str, options: &str) {
    write!(
        out,
        r##"<text x="{x:.2}" y="{y:.2}" fill="#263448" {options}>"##
    )
    .unwrap();
    escape(out, text);
    out.push_str("</text>");
}

fn svg(view_width: f64, view_height: f64, kind: &str, content: &str) -> Result<Diagram> {
    let scale = 1.0_f64.min(4000.0 / view_width).min(4000.0 / view_height);
    if scale < 0.2 {
        return Err("Mermaid hierarchy canvas exceeds readable size");
    }
    let width = (view_width * scale).ceil() as u32;
    let height = (view_height * scale).ceil() as u32;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {view_width} {view_height}" role="img" data-mermaid-kind="{kind}"><g font-family="sans-serif" font-size="13">{content}</g></svg>"#
    );
    Ok(Diagram { svg, width, height })
}

fn icon(out: &mut String, x: f64, y: f64, key: &str) {
    write!(out, r#"<g transform="translate({x:.2} {y:.2})"><title>"#).unwrap();
    escape(out, key);
    out.push_str("</title>");
    let symbol = match key {
        "folder" | "fa:folder" => {
            r##"<path d="M 0 0 H 5 L 8 3 H 15 V 12 H 0 Z" fill="#dbeafe" stroke="#475569"/>"##
        }
        "file" | "fa:file" => {
            r##"<path d="M 2 0 H 9 L 13 4 V 13 H 2 Z M 9 0 V 4 H 13" fill="#f8fafc" stroke="#475569"/>"##
        }
        _ => r##"<path d="M 7 0 L 14 7 L 7 14 L 0 7 Z" fill="#c7d2fe" stroke="#475569"/>"##,
    };
    out.push_str(symbol);
    out.push_str("</g>");
}

fn draw_tree(nodes: &[Line<'_>]) -> Result<Diagram> {
    const LEFT: f64 = 24.0;
    const INDENT: f64 = 25.0;
    const STEP: f64 = 19.0;
    let x = |index: usize| LEFT + INDENT * nodes[index].depth as f64;
    let mut ys = Vec::new();
    let mut row = 26.0;
    let mut width: f64 = 300.0;
    let mut content = String::new();
    for (index, node) in nodes.iter().enumerate() {
        let left = x(index);
        let name_lines = graph::wrap(&node.title);
        let description = graph::wrap(node.description);
        let has_side_note = name_lines.len() == 1 && description.len() <= 1;
        let icon_width = if node.icon.is_some() { 21.0 } else { 0.0 };
        let text_width = name_lines
            .iter()
            .map(|line| measure(line))
            .fold(0.0, f64::max);
        let desc_width = description
            .iter()
            .map(|line| measure(line))
            .fold(0.0, f64::max);
        let right = left
            + icon_width
            + if has_side_note && !description.is_empty() {
                text_width + 16.0 + desc_width
            } else {
                text_width.max(desc_width)
            };
        width = width.max(right + 24.0);
        ys.push(row);
        if let Some(parent) = node.parent {
            write!(
                content,
                r##"<path d="M {:.2} {:.2} V {row:.2} H {:.2}" fill="none" stroke="#94a3b8"/>"##,
                x(parent) - 5.0,
                ys[parent] + 4.0,
                left - 3.0
            )
            .unwrap();
        }
        let lines = name_lines.len() + if has_side_note { 0 } else { description.len() };
        if node.highlight {
            write!(
                content,
                r##"<rect x="{}" y="{}" width="{}" height="{}" rx="3" fill="#fef3c7"/>"##,
                left - 2.0,
                row - 14.0,
                right - left + 6.0,
                STEP * lines.max(1) as f64
            )
            .unwrap();
        }
        write!(content, r#"<g data-tree-depth="{}"><title>"#, node.depth).unwrap();
        escape(&mut content, &node.title);
        if !node.description.is_empty() {
            content.push_str(" — ");
            escape(&mut content, node.description);
        }
        content.push_str("</title>");
        if let Some(key) = node.icon {
            icon(&mut content, left, row - 12.0, key);
        }
        for (index, label) in name_lines.iter().enumerate() {
            text(
                &mut content,
                left + icon_width,
                row + index as f64 * STEP,
                label,
                if node.directory {
                    r#"font-weight="bold""#
                } else {
                    ""
                },
            );
        }
        if has_side_note {
            if let Some(label) = description.first() {
                text(
                    &mut content,
                    left + icon_width + text_width + 16.0,
                    row,
                    label,
                    r#"font-style="italic""#,
                );
            }
        } else {
            for (index, label) in description.iter().enumerate() {
                text(
                    &mut content,
                    left + icon_width,
                    row + (name_lines.len() + index) as f64 * STEP,
                    label,
                    r#"font-style="italic""#,
                );
            }
        }
        content.push_str("</g>");
        row += STEP * lines.max(1) as f64 + 5.0;
    }
    svg(width, row + 12.0, "tree-view", &content)
}

fn fishbone(effect: &str, causes: &[Line<'_>]) -> Result<Diagram> {
    let roots: Vec<_> = causes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| node.parent.is_none().then_some(index))
        .collect();
    let effect_lines = graph::wrap(effect);
    let effect_width = 36.0
        + effect_lines
            .iter()
            .map(|line| measure(line))
            .fold(150.0, f64::max);
    let mut column_left = 48.0;
    let mut groups = Vec::new();
    let mut margin = 80.0_f64;
    for (column, &start) in roots.iter().enumerate() {
        let end = roots.get(column + 1).copied().unwrap_or(causes.len());
        let mut space = 0.0;
        let mut width = 0.0_f64;
        for cause in &causes[start..end] {
            let lines = graph::wrap(&cause.title);
            let label_width = lines.iter().map(|line| measure(line)).fold(0.0, f64::max);
            width = width.max(label_width + 19.0 * cause.depth as f64);
            space += 17.0 * lines.len().max(1) as f64 + 7.0;
        }
        let column_width = width + 94.0;
        margin = margin.max(space + 52.0);
        groups.push((start, end, column_left, column_width, space));
        column_left += column_width;
    }
    let width = column_left + effect_width + 66.0;
    let height = 2.0 * margin + 24.0;
    let head_x = column_left + 24.0;
    let head_height = (effect_lines.len().max(1) as f64 * 19.0 + 26.0).max(46.0);
    let mut content = String::new();
    write!(content, r##"<path d="M 24 {margin:.2} H {head_x:.2}" stroke="#475569" stroke-width="2"/><path d="M {} {} L {head_x:.2} {margin:.2} L {} {}" fill="none" stroke="#475569"/>"##, head_x - 12.0, margin - 6.0, head_x - 12.0, margin + 6.0).unwrap();
    write!(content, r##"<rect x="{head_x:.2}" y="{:.2}" width="{effect_width:.2}" height="{head_height:.2}" rx="7" fill="#eff6ff" stroke="#475569"/>"##, margin - head_height / 2.0).unwrap();
    for (line, label) in effect_lines.iter().enumerate() {
        text(
            &mut content,
            head_x + 15.0,
            margin - head_height / 2.0 + 22.0 + 19.0 * line as f64,
            label,
            r#"font-weight="bold""#,
        );
    }
    for (index, (start, end, left, column_width, space)) in groups.into_iter().enumerate() {
        let above = index % 2 == 0;
        let top = if above {
            margin - space - 30.0
        } else {
            margin + 42.0
        };
        let (bone_x, bone_y) = (left + 8.0, if above { top + 4.0 } else { top - 14.0 });
        write!(content, r##"<path d="M {:.2} {margin:.2} L {bone_x:.2} {bone_y:.2}" stroke="#64748b" stroke-width="1.5"/>"##, left + column_width - 38.0).unwrap();
        write!(content, r##"<rect x="{left:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="4" fill="#ffffff" stroke="#cbd5e1"/>"##, top - 14.0, column_width - 34.0, space + 12.0).unwrap();
        let mut y = top + 3.0;
        let mut anchors = BTreeMap::new();
        for (offset, cause) in causes[start..end].iter().enumerate() {
            let x = left + 15.0 + cause.depth as f64 * 19.0;
            if let Some(&(parent_x, parent_y)) =
                cause.parent.and_then(|parent| anchors.get(&parent))
            {
                write!(content, r##"<path d="M {parent_x:.2} {:.2} V {y:.2} H {:.2}" fill="none" stroke="#94a3b8"/>"##, parent_y + 3.0, x - 3.0).unwrap();
            }
            anchors.insert(start + offset, (x - 7.0, y));
            write!(content, r#"<g data-cause-depth="{}">"#, cause.depth).unwrap();
            for label in graph::wrap(&cause.title) {
                text(
                    &mut content,
                    x,
                    y,
                    label,
                    if cause.depth == 0 {
                        r#"font-weight="bold""#
                    } else {
                        ""
                    },
                );
                y += 17.0;
            }
            content.push_str("</g>");
            y += 7.0;
        }
    }
    svg(width, height, "ishikawa", &content)
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let mut body = source.lines();
    let header = body.next().unwrap_or("").trim().trim_end_matches(';');
    match header {
        "treeView" | "treeView-beta" => draw_tree(&lines(body, true)?),
        "ishikawa" | "ishikawa-beta" => {
            let effect = body
                .find(|line| useful(line))
                .map(str::trim)
                .ok_or("Missing Ishikawa effect")?;
            if effect.chars().count() > 240 {
                return Err("Ishikawa effect exceeds size limit");
            }
            fishbone(effect, &lines(body, false)?)
        }
        _ => Err("Unsupported Mermaid hierarchy type"),
    }
}
