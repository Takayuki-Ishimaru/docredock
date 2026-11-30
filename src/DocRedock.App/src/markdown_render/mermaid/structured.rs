use std::collections::{HashMap, HashSet};

use super::Diagram;

const MAX_NODES: usize = 256;
const MAX_COLS: usize = 64;
const MAX_CARDS: usize = 512;
const MAX_RIBBONS: usize = 512;

fn esc(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(character),
        }
    }
}

fn text(
    x: f64,
    y: f64,
    anchor: &str,
    size: f64,
    weight: &str,
    fill: &str,
    content: &str,
) -> String {
    let mut out = String::from("<text");
    out.push_str(&format!(
        " x=\"{}\" y=\"{}\" font-size=\"{}\"",
        r1(x),
        r1(y),
        r1(size)
    ));
    if anchor != "middle" {
        out.push_str(&format!(" text-anchor=\"{anchor}\""));
    }
    if weight != "normal" {
        out.push_str(&format!(" font-weight=\"{weight}\""));
    }
    out.push_str(&format!(" fill=\"{fill}\">"));
    esc(&mut out, content);
    out.push_str("</text>");
    out
}

fn r1(value: f64) -> String {
    let scaled = (value * 10.0).round() / 10.0;
    let rounded = scaled.round();
    if (scaled - rounded).abs() < f64::EPSILON && rounded.abs() < 1e15 {
        format!("{}", rounded as i64)
    } else {
        format!("{scaled:.1}")
    }
}

fn wrap(label: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut width = 0usize;
    for word in label.split_whitespace() {
        let w = word.chars().count().min(max_chars.max(1));
        if width > 0 && width + 1 + w > max_chars {
            lines.push(std::mem::take(&mut current));
            width = 0;
        }
        if width > 0 {
            current.push(' ');
            width += 1;
        }
        current.push_str(word);
        width += w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn split_csv(line: &str) -> Result<Vec<String>, &'static str> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut had_quotes = false;
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '"' => {
                if quoted && index + 1 < chars.len() && chars[index + 1] == '"' {
                    current.push('"');
                    index += 2;
                    continue;
                }
                quoted = !quoted;
                had_quotes = true;
            }
            ',' if !quoted => {
                fields.push(std::mem::take(&mut current));
            }
            c => current.push(c),
        }
        index += 1;
    }
    if quoted {
        return Err("Unterminated quoted field in Mermaid source");
    }
    let _ = had_quotes;
    fields.push(current);
    Ok(fields)
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => in_quotes = !in_quotes,
            b'%' if !in_quotes && index + 1 < bytes.len() && bytes[index + 1] == b'%' => {
                return &line[..index]
            }
            _ => {}
        }
        index += 1;
    }
    line
}

fn is_junk(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with("%%")
}

fn esc_owned(text: &str) -> String {
    let mut out = String::new();
    esc(&mut out, text);
    out
}

fn push_svg(
    title: &str,
    view_width: u32,
    view_height: u32,
    body: &str,
) -> Result<Diagram, &'static str> {
    if view_width == 0 || view_height == 0 {
        return Err("Empty Mermaid canvas");
    }
    let scale = 1.0_f64
        .min(4000.0 / f64::from(view_width))
        .min(4000.0 / f64::from(view_height));
    if scale < 0.2 {
        return Err("Mermaid canvas exceeds readable drawing dimensions");
    }
    let width = (f64::from(view_width) * scale).ceil() as u32;
    let height = (f64::from(view_height) * scale).ceil() as u32;
    let mut svg = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"");
    svg.push_str(&width.to_string());
    svg.push_str("\" height=\"");
    svg.push_str(&height.to_string());
    svg.push_str("\" viewBox=\"0 0 ");
    svg.push_str(&view_width.to_string());
    svg.push(' ');
    svg.push_str(&view_height.to_string());
    svg.push_str("\" data-mermaid-kind=\"");
    svg.push_str(title);
    svg.push_str("\"><title>");
    esc(&mut svg, title);
    svg.push_str("</title>");
    svg.push_str(body);
    svg.push_str("</svg>");
    Ok(Diagram { svg, width, height })
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    if source.len() > 32 * 1024 {
        return Err("Mermaid source exceeds the diagram size limit");
    }
    if source.chars().any(|character| {
        matches!(character, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{fffe}' | '\u{ffff}')
    }) {
        return Err("Invalid character in Mermaid source");
    }
    let normalized = source.replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    for line in normalized.lines() {
        if lines.len() >= 4096 {
            return Err("Mermaid source exceeds the line limit");
        }
        lines.push(line);
    }
    let first = lines
        .iter()
        .position(|line| !is_junk(line))
        .ok_or("Empty Mermaid diagram")?;
    let header = lines[first].trim().trim_end_matches(';');
    let kind = header.split(':').next().unwrap_or("").trim();
    let body = &lines[first + 1..];
    match kind {
        "packet" | "packet-beta" => render_packet(body),
        "kanban" => render_kanban(body),
        "sankey" | "sankey-beta" => render_sankey(body),
        _ => Err("Unsupported structured Mermaid diagram type"),
    }
}

struct PacketField {
    start: u32,
    end: u32,
    label: String,
}

fn parse_packet_label(rest: &str) -> Result<String, &'static str> {
    let rest = rest.trim();
    let Some(inner) = rest
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            rest.strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
    else {
        return Err("Packet field label must be quoted");
    };
    if inner.trim().is_empty() {
        return Err("Packet field label must not be empty");
    }
    Ok(inner.to_string())
}

fn render_packet(body: &[&str]) -> Result<Diagram, &'static str> {
    let mut fields: Vec<PacketField> = Vec::new();
    let mut next_bit: u32 = 0;
    let mut row_bits: u32 = 32;
    for raw in body {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line == "block" {
            return Err("Unsupported packet block directive");
        }
        if let Some(rest) = line.strip_prefix("start") {
            let value = rest
                .trim()
                .strip_prefix("at")
                .and_then(|tail| tail.trim().parse::<u32>().ok())
                .ok_or("Invalid packet start directive")?;
            if !fields.is_empty() {
                return Err("Packet start directive must precede fields");
            }
            next_bit = value;
            continue;
        }
        if let Some(rest) = line.strip_prefix("row") {
            let value = rest
                .trim()
                .strip_prefix("size")
                .and_then(|tail| tail.trim().parse::<u32>().ok())
                .ok_or("Invalid packet row size directive")?;
            if value == 0 || value > 4096 {
                return Err("Packet row size must be between 1 and 4096");
            }
            row_bits = value;
            continue;
        }
        let (range, rest) = line
            .split_once(':')
            .ok_or("Packet entry must be a range with a quoted label")?;
        let range = range.trim();
        let (start, end) = if let Some(width) = range.strip_prefix('+') {
            let width: u32 = width
                .trim()
                .parse()
                .map_err(|_| "Invalid packet field width")?;
            if width == 0 {
                return Err("Packet field width must be positive");
            }
            let start = next_bit;
            let end = start
                .checked_add(width - 1)
                .ok_or("Packet field exceeds 32-bit range")?;
            (start, end)
        } else {
            let (start, end) = range
                .split_once('-')
                .ok_or("Packet range must be start-end")?;
            let start: u32 = start
                .trim()
                .parse()
                .map_err(|_| "Invalid packet range start")?;
            let end: u32 = end.trim().parse().map_err(|_| "Invalid packet range end")?;
            if start > end {
                return Err("Packet range start must not exceed end");
            }
            (start, end)
        };
        if end == u32::MAX {
            return Err("Packet field exceeds 32-bit range");
        }
        if start < next_bit {
            return Err("Packet fields must not overlap");
        }
        let label = parse_packet_label(rest)?;
        if fields.len() >= MAX_NODES {
            return Err("Packet diagram exceeds the field limit");
        }
        next_bit = end + 1;
        fields.push(PacketField { start, end, label });
    }
    if fields.is_empty() {
        return Err("Packet diagram has no fields");
    }
    let last = fields.last().unwrap().end;
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut row_start = fields[0].start;
    for (index, field) in fields.iter().enumerate() {
        if field.start >= row_start + row_bits {
            rows.push(Vec::new());
            row_start = field.start - (field.start - row_start) % row_bits;
        }
        rows.last_mut().unwrap().push(index);
    }
    let cell = 26.0f64;
    let row_h = 40.0f64;
    let pad = 16.0f64;
    let bits = last + 1;
    let width = (pad * 2.0 + f64::from(bits) * cell) as u32;
    let height = (pad * 2.0 + 22.0 + f64::from(rows.len() as u32) * (row_h + 14.0)) as u32;
    let mut out = String::from("<g font-family=\"sans-serif\">");
    out.push_str(&text(
        f64::from(width) / 2.0,
        pad + 4.0,
        "middle",
        13.0,
        "bold",
        "#222222",
        &format!("{bits}-bit packet"),
    ));
    for (row_index, row) in rows.iter().enumerate() {
        let top = pad + 22.0 + f64::from(row_index as u32) * (row_h + 14.0);
        let mut cursor = fields[*row.first().unwrap()].start;
        let row_end = fields[*row.last().unwrap()].end;
        for &index in row {
            let field = &fields[index];
            if field.start > cursor {
                let gap_bits = field.start - cursor;
                let x = pad + f64::from(cursor - fields[row[0]].start) * cell;
                out.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#f5f5f5\" stroke=\"#cccccc\" stroke-dasharray=\"3 3\"/>",
                    r1(x),
                    r1(top),
                    r1(f64::from(gap_bits) * cell),
                    r1(row_h)
                ));
            }
            let x = pad + f64::from(field.start - fields[row[0]].start) * cell;
            let w = f64::from(field.end - field.start + 1) * cell;
            out.push_str(&format!(
                "<g><title>{} bits {}-{}</title>",
                esc_owned(&field.label),
                field.start,
                field.end
            ));
            out.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#dce9f7\" stroke=\"#4a6fa5\" data-start=\"{}\" data-end=\"{}\"/>",
                r1(x),
                r1(top),
                r1(w),
                r1(row_h),
                field.start,
                field.end
            ));
            let lines = wrap(&field.label, ((w / cell) as usize).saturating_mul(2).max(4));
            let line_h = 11.0;
            let first_y =
                top + row_h / 2.0 - f64::from(lines.len() as u32 - 1) * line_h / 2.0 + 3.5;
            for (li, line) in lines.iter().enumerate() {
                out.push_str(&text(
                    x + w / 2.0,
                    first_y + f64::from(li as u32) * line_h,
                    "middle",
                    9.5,
                    "normal",
                    "#222222",
                    line,
                ));
            }
            out.push_str("</g>");
            cursor = field.end + 1;
        }
        let _ = row_end;
        let ruler_y = top + row_h + 11.0;
        let mut tick = fields[row[0]].start;
        while tick <= row_end + 1 {
            let x = pad + f64::from(tick - fields[row[0]].start) * cell;
            out.push_str(&format!(
                "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#999999\" stroke-width=\"1\"/>",
                r1(x),
                r1(top + row_h),
                r1(x),
                r1(top + row_h + 4.0)
            ));
            out.push_str(&text(
                x,
                ruler_y,
                "middle",
                8.5,
                "normal",
                "#666666",
                &tick.to_string(),
            ));
            tick += 8;
        }
    }
    out.push_str("</g>");
    push_svg("packet", width, height, &out)
}

struct KanbanColumn<'a> {
    name: &'a str,
    cards: Vec<KanbanCard<'a>>,
}

struct KanbanCard<'a> {
    name: &'a str,
    meta: Vec<(&'a str, &'a str)>,
}

fn kanban_label(line: &str) -> Result<(&str, &str, &str), &'static str> {
    let (id, text) = line
        .split_once('[')
        .ok_or("Expected a bracketed Kanban label")?;
    let (title, tail) = text.split_once(']').ok_or("Unterminated Kanban label")?;
    let id = id.trim();
    let title = title.trim();
    if id.contains(char::is_whitespace) || title.is_empty() || title.chars().count() > 300 {
        return Err("Invalid Kanban label or identifier");
    }
    Ok((id, title, tail.trim()))
}

fn kanban_metadata(mut tail: &str) -> Result<Vec<(&str, &str)>, &'static str> {
    let mut metadata = Vec::new();
    if tail.is_empty() {
        return Ok(metadata);
    }
    tail = tail
        .strip_prefix("@{")
        .and_then(|text| text.strip_suffix('}'))
        .ok_or("Invalid Kanban card metadata")?
        .trim();
    while !tail.is_empty() {
        let (key, rest) = tail
            .split_once(':')
            .ok_or("Kanban metadata is missing its value")?;
        let key = key.trim();
        if !matches!(key, "assigned" | "ticket" | "priority")
            || metadata.iter().any(|(prior, _)| *prior == key)
        {
            return Err("Unsupported or duplicate Kanban metadata key");
        }
        let rest = rest.trim_start();
        let (value, rest) =
            if let Some(quote) = rest.chars().next().filter(|&c| c == '\'' || c == '"') {
                rest[1..]
                    .split_once(quote)
                    .ok_or("Unterminated Kanban metadata quotation")?
            } else {
                let comma = rest.find(',').unwrap_or(rest.len());
                rest.split_at(comma)
            };
        let value = value.trim();
        if value.is_empty()
            || value.chars().count() > 128
            || (key == "priority" && !matches!(value, "Very High" | "High" | "Low" | "Very Low"))
        {
            return Err("Invalid Kanban metadata value");
        }
        metadata.push((key, value));
        tail = rest.trim_start();
        if !tail.is_empty() {
            tail = tail
                .strip_prefix(',')
                .ok_or("Kanban metadata needs comma separators")?
                .trim_start();
        }
    }
    Ok(metadata)
}

fn render_kanban(body: &[&str]) -> Result<Diagram, &'static str> {
    let mut columns: Vec<KanbanColumn<'_>> = Vec::new();
    let mut ids = HashSet::new();
    let mut cards_total = 0;
    let mut column_indent = None;
    for raw in body {
        let entry = raw.trim();
        if entry.is_empty() || entry.starts_with("%%") {
            continue;
        }
        if ["click ", "link ", "class ", "style ", "event "]
            .iter()
            .any(|directive| entry.starts_with(directive))
            || entry.contains(":::")
        {
            return Err("Unsupported Kanban styling or interaction directive");
        }
        let indent: usize = raw
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();
        if column_indent.is_none_or(|base| indent <= base) {
            let (id, name, tail) = if entry.contains('[') {
                kanban_label(entry)?
            } else {
                ("", entry, "")
            };
            if !tail.is_empty() || name.chars().count() > 120 || columns.len() == MAX_COLS {
                return Err("Invalid Kanban column or column limit");
            }
            if !id.is_empty() && !ids.insert(id) {
                return Err("Repeated Kanban identifier");
            }
            column_indent.get_or_insert(indent);
            columns.push(KanbanColumn {
                name,
                cards: Vec::new(),
            });
        } else {
            let (id, name, tail) = kanban_label(entry)?;
            if cards_total == MAX_CARDS || !id.is_empty() && !ids.insert(id) {
                return Err("Exceeded Kanban card limit or repeated an identifier");
            }
            cards_total += 1;
            let meta = kanban_metadata(tail)?;
            columns
                .last_mut()
                .ok_or("Kanban card needs a column")?
                .cards
                .push(KanbanCard { name, meta });
        }
    }
    if columns.is_empty() {
        return Err("Kanban diagram has no columns");
    }

    let (pad, col_width, gap, line_height) = (16.0, 224.0, 18.0, 15.0);
    let mut column_parts = Vec::new();
    let headings: Vec<_> = columns.iter().map(|column| wrap(column.name, 22)).collect();
    let heading_height =
        18.0 + headings.iter().map(Vec::len).max().unwrap_or(1) as f64 * line_height;
    let card_top = pad + heading_height + 14.0;
    let mut bottom = card_top;
    for (index, column) in columns.iter().enumerate() {
        let x = pad + index as f64 * (col_width + gap);
        let mut cards = String::new();
        let mut y = card_top;
        for card in &column.cards {
            let labels = wrap(card.name, 25);
            let metadata: Vec<_> = card
                .meta
                .iter()
                .flat_map(|(key, value)| wrap(&format!("{key}: {value}"), 26))
                .collect();
            let height = 16.0 + (labels.len() + metadata.len()) as f64 * line_height;
            cards.push_str(&format!(
                r##"<g><title>{}</title><rect x="{}" y="{y}" width="{}" height="{height}" rx="4" fill="#ffffff" stroke="#8fa6c6"/>"##,
                esc_owned(card.name), x + 8.0, col_width - 16.0
            ));
            for (n, line) in labels.iter().chain(&metadata).enumerate() {
                let is_meta = n >= labels.len();
                cards.push_str(&text(
                    x + 17.0,
                    y + 17.0 + n as f64 * line_height,
                    "start",
                    if is_meta { 10.0 } else { 11.0 },
                    "normal",
                    if is_meta { "#475569" } else { "#222222" },
                    line,
                ));
            }
            cards.push_str("</g>");
            y += height + 8.0;
        }
        bottom = bottom.max(y);
        column_parts.push(cards);
    }
    let width = (pad * 2.0 + columns.len() as f64 * (col_width + gap) - gap).ceil() as u32;
    let height = (bottom + pad + 4.0).ceil() as u32;
    let mut out = String::from("<g font-family=\"sans-serif\">");
    for (index, (column, cards)) in columns.iter().zip(&column_parts).enumerate() {
        let x = pad + index as f64 * (col_width + gap);
        let body_height = bottom - card_top + 12.0;
        out.push_str(&format!(
            r##"<g><title>{}</title><rect x="{x}" y="{pad}" width="{col_width}" height="{heading_height}" rx="6" fill="#e8eef7" stroke="#4a6fa5"/><rect x="{x}" y="{}" width="{col_width}" height="{body_height}" rx="6" fill="#fafbfd" stroke="#c9d4e4"/>"##,
            esc_owned(column.name), card_top - 6.0
        ));
        for (n, line) in headings[index].iter().enumerate() {
            out.push_str(&text(
                x + col_width / 2.0,
                pad + 20.0 + n as f64 * line_height,
                "middle",
                13.0,
                "bold",
                "#223354",
                line,
            ));
        }
        out.push_str(cards);
        out.push_str("</g>");
    }
    out.push_str("</g>");
    push_svg("kanban", width, height, &out)
}

struct SankeyNode {
    name: String,
    rank: usize,
    inflow: f64,
    outflow: f64,
    y: f64,
    height: f64,
}

struct SankeyLink {
    source: usize,
    target: usize,
    weight: f64,
}

fn render_sankey(body: &[&str]) -> Result<Diagram, &'static str> {
    let mut names: Vec<String> = Vec::new();
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut links: Vec<SankeyLink> = Vec::new();
    for raw in body {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let fields = split_csv(line)?;
        if fields.len() != 3 {
            return Err("Sankey entry must be source,target,weight");
        }
        let source = fields[0].trim().to_string();
        let target = fields[1].trim().to_string();
        if source.is_empty() || target.is_empty() {
            return Err("Sankey node name must not be empty");
        }
        if source == target {
            return Err("Sankey link must not connect a node to itself");
        }
        let weight: f64 = fields[2]
            .trim()
            .parse()
            .map_err(|_| "Invalid sankey weight")?;
        if !weight.is_finite() || weight <= 0.0 {
            return Err("Sankey weight must be finite and positive");
        }
        let resolve = |name: &str,
                       names: &mut Vec<String>,
                       ids: &mut HashMap<String, usize>|
         -> Result<usize, &'static str> {
            if let Some(&index) = ids.get(name) {
                return Ok(index);
            }
            if names.len() >= MAX_NODES {
                return Err("Sankey diagram exceeds the node limit");
            }
            let index = names.len();
            names.push(name.to_string());
            ids.insert(name.to_string(), index);
            Ok(index)
        };
        let source = resolve(&source, &mut names, &mut ids)?;
        let target = resolve(&target, &mut names, &mut ids)?;
        if links.len() >= MAX_RIBBONS {
            return Err("Sankey diagram exceeds the link limit");
        }
        links.push(SankeyLink {
            source,
            target,
            weight,
        });
    }
    if names.is_empty() {
        return Err("Sankey diagram has no flows");
    }
    let count = names.len();
    let mut nodes: Vec<SankeyNode> = names
        .into_iter()
        .map(|name| SankeyNode {
            name,
            rank: 0,
            inflow: 0.0,
            outflow: 0.0,
            y: 0.0,
            height: 0.0,
        })
        .collect();
    let mut indegree = vec![0usize; count];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, link) in links.iter().enumerate() {
        nodes[link.source].outflow += link.weight;
        nodes[link.target].inflow += link.weight;
        indegree[link.target] += 1;
        outgoing[link.source].push(index);
    }
    let mut queue: Vec<usize> = (0..count).filter(|&node| indegree[node] == 0).collect();
    let mut order: Vec<usize> = Vec::with_capacity(count);
    let mut remaining = indegree.clone();
    while let Some(node) = queue.pop() {
        order.push(node);
        for &edge in &outgoing[node] {
            let target = links[edge].target;
            let candidate = nodes[node].rank + 1;
            if candidate > nodes[target].rank {
                nodes[target].rank = candidate;
            }
            remaining[target] -= 1;
            if remaining[target] == 0 {
                queue.push(target);
            }
        }
    }
    if order.len() != count {
        return Err("Sankey diagram contains a cycle");
    }
    let max_rank = nodes.iter().map(|node| node.rank).max().unwrap_or(0);
    let node_w = 16.0f64;
    let pad = 20.0f64;
    let col_gap = 150.0f64;
    let width = (pad * 2.0 + node_w + f64::from(max_rank as u32) * (col_gap + node_w)) as u32;
    let mut total_value = 0.0f64;
    for node in &mut nodes {
        node.height = node.inflow.max(node.outflow);
        total_value += node.height;
    }
    if !total_value.is_finite() || total_value <= 0.0 {
        return Err("Sankey weights overflow the supported range");
    }
    let mut per_rank: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (index, node) in nodes.iter().enumerate() {
        per_rank[node.rank].push(index);
    }
    let mut max_rank_total = 0.0f64;
    for rank_nodes in &per_rank {
        let sum: f64 = rank_nodes.iter().map(|&i| nodes[i].height).sum();
        if sum > max_rank_total {
            max_rank_total = sum;
        }
    }
    let pixels = |weight: f64| weight / max_rank_total * 240.0;
    let mut content_height = 0.0f64;
    for rank_nodes in &per_rank {
        let mut y = 0.0f64;
        for &index in rank_nodes.iter() {
            nodes[index].y = y;
            y += pixels(nodes[index].height) + 12.0;
        }
        content_height = content_height.max(y);
    }
    let mut edges_by_source: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut edges_by_target: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, link) in links.iter().enumerate() {
        edges_by_source[link.source].push(index);
        edges_by_target[link.target].push(index);
    }
    let mut out_off = vec![0.0f64; links.len()];
    let mut in_off = vec![0.0f64; links.len()];
    for index in 0..count {
        edges_by_source[index].sort_by(|&a, &b| {
            let (ta, tb) = (links[a].target, links[b].target);
            nodes[ta].rank.cmp(&nodes[tb].rank).then(
                nodes[ta]
                    .y
                    .partial_cmp(&nodes[tb].y)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        let mut offset = 0.0f64;
        for &edge in &edges_by_source[index] {
            out_off[edge] = offset;
            offset += pixels(links[edge].weight);
        }
        edges_by_target[index].sort_by(|&a, &b| {
            let (sa, sb) = (links[a].source, links[b].source);
            nodes[sa].rank.cmp(&nodes[sb].rank).then(
                nodes[sa]
                    .y
                    .partial_cmp(&nodes[sb].y)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        let mut offset = 0.0f64;
        for &edge in &edges_by_target[index] {
            in_off[edge] = offset;
            offset += pixels(links[edge].weight);
        }
    }
    let height = (pad * 2.0 + 24.0 + content_height) as u32;
    let mut out = String::new();
    out.push_str("<g font-family=\"sans-serif\">");
    for (edge, link) in links.iter().enumerate() {
        let source = &nodes[link.source];
        let target = &nodes[link.target];
        let thickness = pixels(link.weight);
        let x0 = pad + f64::from(source.rank as u32) * (col_gap + node_w) + node_w;
        let x1 = pad + f64::from(target.rank as u32) * (col_gap + node_w);
        let y0 = pad + 24.0 + source.y + out_off[edge];
        let y1 = pad + 24.0 + target.y + in_off[edge];
        let mid = (x0 + x1) / 2.0;
        out.push_str(&format!(
            "<path d=\"M {x0} {ys0} C {mid} {ys0} {mid} {yt0} {x1} {yt0} L {x1} {yt1} C {mid} {yt1} {mid} {ys1} {x0} {ys1} Z\" fill=\"#4a6fa5\" fill-opacity=\"0.35\" stroke=\"none\" data-weight=\"{weight}\"/>",
            x0 = r1(x0),
            ys0 = r1(y0),
            mid = r1(mid),
            yt0 = r1(y1),
            x1 = r1(x1),
            yt1 = r1(y1 + thickness),
            ys1 = r1(y0 + thickness),
            weight = link.weight
        ));
    }
    for (index, node) in nodes.iter().enumerate() {
        let x = pad + f64::from(node.rank as u32) * (col_gap + node_w);
        let y = pad + 24.0 + node.y;
        out.push_str(&format!(
            "<g><title>{} weight {}</title>",
            esc_owned(&node.name),
            node.inflow.max(node.outflow)
        ));
        out.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#2f5d8a\"/>",
            r1(x),
            r1(y),
            r1(node_w),
            r1(pixels(node.height).max(2.0))
        ));
        let short: String = node.name.chars().take(18).collect();
        let label_x = if node.rank == max_rank {
            x - 6.0
        } else {
            x + node_w + 6.0
        };
        let anchor = if node.rank == max_rank {
            "end"
        } else {
            "start"
        };
        out.push_str(&text(
            label_x,
            y + pixels(node.height).max(2.0) / 2.0 + 3.5,
            anchor,
            11.0,
            "normal",
            "#222222",
            &short,
        ));
        out.push_str("</g>");
        let _ = index;
    }
    out.push_str("</g>");
    push_svg("sankey", width, height, &out)
}
