use super::styles::{self, Style, Styles};
use super::Diagram;

const MAX_LABEL_CHARS: usize = 64;
const MAX_NODES: usize = 512;
const MAX_DEPTH: usize = 16;
const MAX_AXES: usize = 32;
const MAX_CURVES: usize = 16;
const NUM_MIN: f64 = 1.0e-100;
const NUM_MAX: f64 = 1.0e100;

fn esc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    super::escape(&mut out, value);
    out
}

fn num(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let mut s = format!("{:.2}", v);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" {
        s = "0".to_string();
    }
    s
}

fn value_text(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{}", v)
    }
}

fn parse_limited(text: &str) -> Result<f64, &'static str> {
    let text = text.trim();
    let value: f64 = text.parse().map_err(|_| "Invalid Mermaid plot value")?;
    if !value.is_finite() {
        return Err("Mermaid plot value must be finite");
    }
    if value == 0.0 {
        let significand = text.split(['e', 'E']).next().unwrap_or_default();
        if significand.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
            return Err("Mermaid plot value underflows the supported numeric range");
        }
    } else if !(NUM_MIN..=NUM_MAX).contains(&value.abs()) {
        return Err("Mermaid plot value exceeds the supported numeric range");
    }
    Ok(value)
}

fn shorten(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

fn quoted_prefix(s: &str) -> Result<Option<(String, &str)>, &'static str> {
    let Some(q @ ('"' | '\'')) = s.chars().next() else {
        return Ok(None);
    };
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some((_, e)) if e == '"' || e == '\'' || e == '\\' => out.push(e),
                _ => return Err("Invalid escape sequence in quoted string"),
            }
            continue;
        }
        if c == q {
            return Ok(Some((out, s[1 + i + c.len_utf8()..].trim_start())));
        }
        out.push(c);
    }
    Err("Unterminated quoted string")
}

fn decode_quoted(s: &str) -> Result<String, &'static str> {
    let s = s.trim();
    match quoted_prefix(s)? {
        None => Ok(s.to_string()),
        Some((decoded, "")) => Ok(decoded),
        Some(_) => Err("Unexpected text after quoted string"),
    }
}

fn split_list(inner: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in inner.chars() {
        match quote {
            Some(q) => {
                if escaped {
                    cur.push(c);
                    escaped = false;
                } else if c == '\\' {
                    cur.push(c);
                    escaped = true;
                } else {
                    if c == q {
                        quote = None;
                    }
                    cur.push(c);
                }
            }
            None => {
                if c == ',' {
                    items.push(cur.clone());
                    cur.clear();
                } else {
                    if c == '"' || c == '\'' {
                        quote = Some(c);
                    }
                    cur.push(c);
                }
            }
        }
    }
    items.push(cur);
    items
}

fn bracket_body(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if !rest.starts_with('[') {
        return None;
    }
    let mut quote = None;
    let mut escaped = false;
    let end = rest.char_indices().skip(1).find_map(|(index, character)| {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if character == '\\' {
                escaped = true;
            } else if character == mark {
                quote = None;
            }
        } else if matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if character == ']' {
            return Some(index);
        }
        None
    })?;
    Some((&rest[1..end], rest[end + 1..].trim()))
}

struct TNode {
    label: String,
    value: Option<f64>,
    children: Vec<usize>,
    parent: Option<usize>,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn parse_treemap_line(text: &str) -> Result<(String, Option<f64>), &'static str> {
    let (label, rest) = quoted_prefix(text)?.ok_or("Treemap node label must be quoted")?;
    if label.trim().is_empty() || label.chars().count() > MAX_LABEL_CHARS {
        return Err("Invalid treemap node label length");
    }
    let value = if rest.is_empty() {
        None
    } else {
        let value = rest
            .strip_prefix(':')
            .ok_or("Missing colon before treemap value")?;
        let value = parse_limited(value)?;
        if value < 0.0 {
            return Err("Treemap node weight must be nonnegative");
        }
        Some(value)
    };
    Ok((label, value))
}

fn treemap_weight(node: &TNode, weights: &[f64]) -> Result<f64, &'static str> {
    if let Some(value) = node.value {
        return Ok(value);
    }
    if node.children.is_empty() {
        return Err("Treemap leaf node requires a value");
    }
    let total: f64 = node.children.iter().map(|&child| weights[child]).sum();
    if !total.is_finite() || total > NUM_MAX {
        return Err("Treemap node weight exceeds the supported numeric range");
    }
    Ok(total)
}

fn worst_row_ratio(row: &[f64], side: f64) -> f64 {
    let sum: f64 = row.iter().sum();
    if sum <= 0.0 || side <= 0.0 {
        return f64::MAX;
    }
    let s2 = sum * sum;
    let w2 = side * side;
    let mut worst = 0.0f64;
    for a in row {
        if *a <= 0.0 {
            continue;
        }
        let ratio = (s2 / (a * w2)).max((a * w2) / s2);
        if ratio > worst {
            worst = ratio;
        }
    }
    worst
}

fn layout_children(
    weights: &[f64],
    indices: &[usize],
    rect: Rect,
) -> Result<Vec<(usize, Rect)>, &'static str> {
    let mut out = Vec::new();
    let total: f64 = weights.iter().sum();
    if total <= 0.0 {
        return Ok(out);
    }
    let mut order: Vec<usize> = (0..indices.len()).filter(|&i| weights[i] > 0.0).collect();
    order.sort_by(|a, b| weights[*b].total_cmp(&weights[*a]));
    let areas: Vec<f64> = order
        .iter()
        .map(|i| weights[*i] / total * rect.w * rect.h)
        .collect();
    let mut pos = 0usize;
    let mut cur = rect;
    while pos < order.len() {
        let side = cur.w.min(cur.h);
        if side < 0.01 {
            return Err("Treemap weights exceed the drawable resolution");
        }
        let mut row = vec![pos];
        let mut row_areas = vec![areas[pos]];
        let mut best = worst_row_ratio(&row_areas, side);
        let mut next = pos + 1;
        while next < order.len() {
            row_areas.push(areas[next]);
            let candidate = worst_row_ratio(&row_areas, side);
            if candidate > best {
                row_areas.pop();
                break;
            }
            best = candidate;
            row.push(next);
            next += 1;
        }
        let row_area: f64 = row_areas.iter().sum();
        let horizontal = cur.w <= cur.h;
        let thickness = if horizontal {
            row_area / cur.w
        } else {
            row_area / cur.h
        };
        let mut cursor = if horizontal { cur.x } else { cur.y };
        for k in &row {
            let node_index = indices[order[*k]];
            let a = areas[*k];
            let span = a / thickness;
            let r = if horizontal {
                let r = Rect {
                    x: cursor,
                    y: cur.y,
                    w: span,
                    h: thickness,
                };
                cursor += span;
                r
            } else {
                let r = Rect {
                    x: cur.x,
                    y: cursor,
                    w: thickness,
                    h: span,
                };
                cursor += span;
                r
            };
            out.push((node_index, r));
        }
        if horizontal {
            cur.y += thickness;
            cur.h -= thickness;
        } else {
            cur.x += thickness;
            cur.w -= thickness;
        }
        pos = next;
    }
    Ok(out)
}

const TREEMAP_COLORS: [&str; 8] = [
    "#5b8ff9", "#5ad8a6", "#f6bd16", "#e8684a", "#6dc8ec", "#945fb9", "#ff9845", "#1aac9a",
];

fn treemap_layout(
    nodes: &[TNode],
    weights: &[f64],
    index: usize,
    rect: Rect,
    leaves: &mut Vec<(usize, Rect)>,
    groups: &mut Vec<(usize, Rect)>,
) -> Result<(), &'static str> {
    if rect.w.min(rect.h) < 0.01 {
        return Err("Treemap weights exceed the drawable resolution");
    }
    let node = &nodes[index];
    if node.children.is_empty() {
        leaves.push((index, rect));
        return Ok(());
    }
    if !node.label.is_empty() {
        groups.push((index, rect));
    }
    let pad = 4.0_f64.min(rect.w * 0.05).min(rect.h * 0.05);
    let header = if !node.label.is_empty() && rect.h >= 52.0 {
        20.0
    } else {
        0.0
    };
    let inner = Rect {
        x: rect.x + pad,
        y: rect.y + header + pad,
        w: rect.w - 2.0 * pad,
        h: rect.h - header - 2.0 * pad,
    };
    let child_weights: Vec<f64> = node.children.iter().map(|&i| weights[i]).collect();
    for (child, child_rect) in layout_children(&child_weights, &node.children, inner)? {
        treemap_layout(nodes, weights, child, child_rect, leaves, groups)?;
    }
    Ok(())
}

fn render_treemap(body: &str) -> Result<Diagram, &'static str> {
    let mut nodes: Vec<TNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut root_indent = None;
    let mut styles = Styles::default();
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line.starts_with("classDef ") {
            styles.parse(line.trim_end_matches(';'))?;
            continue;
        }
        let indent: usize = raw
            .bytes()
            .take_while(|&c| matches!(c, b' ' | b'\t'))
            .map(|c| if c == b'\t' { 4 } else { 1 })
            .sum();
        let common_indent = *root_indent.get_or_insert(indent);
        if indent < common_indent {
            return Err("Inconsistent treemap root indentation");
        }
        while stack.last().is_some_and(|&(prior, _)| prior >= indent) {
            stack.pop();
        }
        if nodes.len() >= MAX_NODES || stack.len() >= MAX_DEPTH {
            return Err("Treemap exceeds node or depth limit");
        }
        let (line, class) = line
            .rsplit_once(":::")
            .filter(|(_, name)| styles::identifier(name.trim()))
            .map_or((line, None), |(line, class)| {
                (line.trim_end(), Some(class.trim()))
            });
        let (label, value) = parse_treemap_line(line)?;
        let index = nodes.len();
        if let Some(class) = class {
            styles.assign(&index.to_string(), class)?;
        }
        let parent = stack.last().map(|&(_, index)| index);
        if let Some(&(_, parent)) = stack.last() {
            if nodes[parent].value.is_some() {
                return Err("Treemap leaf node cannot have children");
            }
            nodes[parent].children.push(index);
        } else {
            roots.push(index);
        }
        nodes.push(TNode {
            label,
            value,
            children: Vec::new(),
            parent,
        });
        stack.push((indent, index));
    }
    if roots.is_empty() {
        return Err("Treemap requires at least one node");
    }
    let virtual_root = if roots.len() == 1 {
        roots[0]
    } else {
        nodes.push(TNode {
            label: String::new(),
            value: None,
            children: roots.clone(),
            parent: None,
        });
        nodes.len() - 1
    };
    let mut weights = vec![0.0f64; nodes.len()];
    let ordinary_nodes = nodes.len() - usize::from(roots.len() > 1);
    styles.check(
        |id| {
            id.parse::<usize>()
                .is_ok_and(|index| index < ordinary_nodes)
        },
        0,
    )?;
    let mut opacity = vec![1.0; nodes.len()];
    let node_styles: Vec<_> = (0..nodes.len())
        .map(|index| styles.target(&index.to_string()))
        .collect();
    for (index, node) in nodes.iter().enumerate() {
        let local = node_styles[index]
            .value("opacity", "1")
            .parse::<f64>()
            .unwrap();
        opacity[index] = local * node.parent.map_or(1.0, |parent| opacity[parent]);
    }
    for i in (0..ordinary_nodes).rev() {
        weights[i] = treemap_weight(&nodes[i], &weights)?;
    }
    if roots.len() > 1 {
        weights[virtual_root] = treemap_weight(&nodes[virtual_root], &weights)?;
    }
    if weights[virtual_root] <= 0.0 {
        return Err("Treemap total weight must be positive");
    }
    let width = 960u32;
    let height = 600u32;
    let mut leaves: Vec<(usize, Rect)> = Vec::new();
    let mut groups: Vec<(usize, Rect)> = Vec::new();
    let plot = Rect {
        x: 16.0,
        y: 44.0,
        w: (width - 32) as f64,
        h: (height - 60) as f64,
    };
    treemap_layout(
        &nodes,
        &weights,
        virtual_root,
        plot,
        &mut leaves,
        &mut groups,
    )?;
    let title = if roots.len() == 1 && opacity[roots[0]] > 0.0 {
        nodes[roots[0]].label.clone()
    } else {
        "Treemap".to_string()
    };
    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-mermaid-kind=\"treemap\" font-family=\"sans-serif\" font-size=\"12\">"
    ));
    s.push_str(&format!(
        "<title>{}</title>",
        esc(&shorten(&title, MAX_LABEL_CHARS))
    ));
    s.push_str(&format!(
        "<text x=\"16\" y=\"28\" font-size=\"16\" data-kind=\"title\">{}</text>",
        esc(&shorten(&title, MAX_LABEL_CHARS))
    ));
    for (index, rect) in &groups {
        let node_style = &node_styles[*index];
        let text = node_style.text("#333333");
        let paint = node_style.paint("none", "none", "1", "");
        s.push_str(&format!(
            "<g data-kind=\"group\" data-label=\"{}\" opacity=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" {paint}/>",
            esc(&shorten(&nodes[*index].label, MAX_LABEL_CHARS)), opacity[*index],
            num(rect.x), num(rect.y), num(rect.w), num(rect.h)
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" {text} data-kind=\"group-label\">{}</text>",
            num(rect.x + 6.0),
            num(rect.y + 15.0),
            esc(&shorten(&nodes[*index].label, MAX_LABEL_CHARS))
        ));
        s.push_str("</g>");
    }
    let default_leaf = Style::parse("fill-opacity:0.75").unwrap();
    for (index, rect) in &leaves {
        let weight = weights[*index];
        let fill = TREEMAP_COLORS[*index % TREEMAP_COLORS.len()];
        let mut style = default_leaf.clone();
        style.merge(&node_styles[*index]);
        let paint = style.paint(fill, "#ffffff", "1", "");
        let text = style.text("#1a1a1a");
        s.push_str(&format!(
            "<g opacity=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" {paint} data-kind=\"node\" data-weight=\"{}\" data-label=\"{}\"/>",
            opacity[*index],
            num(rect.x),
            num(rect.y),
            num(rect.w),
            num(rect.h),
            value_text(weight),
            esc(&shorten(&nodes[*index].label, MAX_LABEL_CHARS))
        ));
        if rect.w > 40.0 && rect.h > 24.0 {
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" {text} data-kind=\"node-label\" data-label=\"{}\">{}</text>",
                num(rect.x + 5.0),
                num(rect.y + 16.0),
                esc(&shorten(&nodes[*index].label, MAX_LABEL_CHARS)),
                esc(&shorten(&nodes[*index].label, MAX_LABEL_CHARS))
            ));
            if rect.h >= 38.0 {
                s.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" {text} data-kind=\"node-value\">{}</text>",
                    num(rect.x + 5.0),
                    num(rect.y + 31.0),
                    value_text(weight),
                ));
            }
        }
        s.push_str("</g>");
    }
    s.push_str("</svg>");
    Ok(Diagram {
        svg: s,
        width,
        height,
    })
}

fn is_valid_plot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_axis_spec(item: &str) -> Result<(String, String), &'static str> {
    let item = item.trim();
    let (head, after) = match item.find('[') {
        Some(i) => (item[..i].trim(), &item[i..]),
        None => (item, ""),
    };
    let id = decode_quoted(head)?.trim().to_string();
    if !is_valid_plot_id(&id) {
        return Err("Invalid radar axis identifier");
    }
    if after.is_empty() {
        return Ok((id.clone(), id));
    }
    let (inner, rest) = bracket_body(after).ok_or("Malformed radar axis label list")?;
    if !rest.is_empty() {
        return Err("Unexpected tokens after radar axis label");
    }
    let parts = split_list(inner);
    if parts.len() != 1 {
        return Err("Radar axis label must be a single string");
    }
    let label = decode_quoted(parts[0].trim())?;
    if label.trim().is_empty() {
        return Err("Empty radar axis label");
    }
    Ok((id, shorten(&label, MAX_LABEL_CHARS)))
}

fn parse_curve_body(inner: &str, axes: &[(String, String)]) -> Result<Vec<f64>, &'static str> {
    let parts = split_list(inner);
    if parts.is_empty() || (parts.len() == 1 && parts[0].trim().is_empty()) {
        return Err("Empty radar curve data");
    }
    if parts.len() > axes.len() {
        return Err("Radar curve has more values than axes");
    }
    let keyed = parts.iter().any(|p| p.contains(':'));
    let mut values = vec![f64::NAN; axes.len()];
    if keyed {
        let mut seen = vec![false; axes.len()];
        for part in &parts {
            let (name, raw) = part
                .split_once(':')
                .ok_or("Radar curve values must be keyed or positional")?;
            let name = decode_quoted(name.trim())?;
            let pos = axes
                .iter()
                .position(|(id, _)| *id == name)
                .ok_or("Unknown radar axis identifier in curve")?;
            if seen[pos] {
                return Err("Duplicate radar axis key in curve");
            }
            seen[pos] = true;
            values[pos] = parse_limited(raw)?;
        }
        if seen.iter().any(|s| !s) {
            return Err("Radar curve must define every axis");
        }
    } else {
        if parts.len() != axes.len() {
            return Err("Radar curve positional values must match the axis count");
        }
        for (i, part) in parts.iter().enumerate() {
            values[i] = parse_limited(part)?;
        }
    }
    Ok(values)
}

fn delimited_curve(input: &str) -> Result<(&str, &str, &str), &'static str> {
    let mut opening = None;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if character == '\\' {
                escaped = true;
            } else if character == mark {
                quote = None;
            }
        } else if matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if character == '{' && opening.is_none() {
            opening = Some(index);
        } else if character == '}' {
            let start = opening.ok_or("Radar curve is missing its data block")?;
            return Ok((
                &input[..start],
                &input[start + 1..index],
                input[index + 1..].trim_start(),
            ));
        }
    }
    Err("Unterminated radar curve data block")
}

struct Radar {
    title: Option<String>,
    axes: Vec<(String, String)>,
    curves: Vec<(String, String, Vec<f64>)>,
    min: Option<f64>,
    max: Option<f64>,
    graticule: Option<String>,
    ticks: Option<u32>,
    legend: bool,
}

fn render_radar(body: &str) -> Result<Diagram, &'static str> {
    let mut r = Radar {
        title: None,
        axes: Vec::new(),
        curves: Vec::new(),
        min: None,
        max: None,
        graticule: None,
        ticks: None,
        legend: true,
    };
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let line = line.trim_end_matches(';');
        let (kw, rest) = match line.find(char::is_whitespace) {
            Some(i) => (&line[..i], line[i..].trim()),
            None => (line, ""),
        };
        match kw {
            "title" => {
                if r.title.is_some() || rest.is_empty() {
                    return Err("Invalid radar title directive");
                }
                r.title = Some(shorten(&decode_quoted(rest)?, MAX_LABEL_CHARS));
            }
            "axis" => {
                if !r.curves.is_empty() {
                    return Err("Radar axes must be declared before curves");
                }
                for item in split_list(rest) {
                    if r.axes.len() >= MAX_AXES {
                        return Err("Radar exceeds axis limit");
                    }
                    let spec = parse_axis_spec(&item)?;
                    if r.axes.iter().any(|(id, _)| *id == spec.0) {
                        return Err("Duplicate radar axis identifier");
                    }
                    r.axes.push(spec);
                }
            }
            "curve" => {
                let mut definitions = rest;
                loop {
                    if r.curves.len() >= MAX_CURVES {
                        return Err("Radar exceeds curve limit");
                    }
                    let (head, data, tail) = delimited_curve(definitions)?;
                    let (id, label) = parse_axis_spec(head)?;
                    if r.curves.iter().any(|(existing, _, _)| *existing == id) {
                        return Err("Duplicate radar curve identifier");
                    }
                    let values = parse_curve_body(data, &r.axes)?;
                    r.curves.push((id, label, values));
                    if tail.is_empty() {
                        break;
                    }
                    definitions = tail
                        .strip_prefix(',')
                        .ok_or("Expected a comma between radar curves")?
                        .trim_start();
                }
            }
            "min" | "max" => {
                let value = parse_limited(rest)?;
                if kw == "min" {
                    if r.min.is_some() {
                        return Err("Duplicate radar min directive");
                    }
                    r.min = Some(value);
                } else {
                    if r.max.is_some() {
                        return Err("Duplicate radar max directive");
                    }
                    r.max = Some(value);
                }
            }
            "graticule" => {
                if rest != "circle" && rest != "polygon" {
                    return Err("Unsupported radar graticule type");
                }
                if r.graticule.is_some() {
                    return Err("Duplicate radar graticule directive");
                }
                r.graticule = Some(rest.to_string());
            }
            "ticks" => {
                if r.ticks.is_some() {
                    return Err("Duplicate radar ticks directive");
                }
                let ticks: u32 = rest
                    .trim()
                    .parse()
                    .map_err(|_| "Invalid radar tick count")?;
                if !(2..=12).contains(&ticks) {
                    return Err("Radar tick count out of supported range");
                }
                r.ticks = Some(ticks);
            }
            "showLegend" => {
                r.legend = match rest {
                    "true" => true,
                    "false" => false,
                    _ => return Err("Invalid radar showLegend value"),
                };
            }
            _ => return Err("Unsupported radar directive"),
        }
    }
    if r.axes.is_empty() {
        return Err("Radar requires at least one axis");
    }
    if r.curves.is_empty() {
        return Err("Radar requires at least one curve");
    }
    let observed_max = r
        .curves
        .iter()
        .flat_map(|(_, _, v)| v.iter().copied())
        .fold(f64::NEG_INFINITY, f64::max);
    let lo = r.min.unwrap_or(0.0);
    let hi = r.max.unwrap_or(observed_max);
    if !(lo < hi) {
        return Err("Radar scale minimum must be below maximum");
    }
    for (_, _, values) in &r.curves {
        for v in values {
            if *v < lo || *v > hi {
                return Err("Radar curve value outside the configured scale");
            }
        }
    }
    Ok(radar_svg(&r, lo, hi))
}

const RADAR_COLORS: [&str; 8] = [
    "#5b8ff9", "#e8684a", "#5ad8a6", "#f6bd16", "#945fb9", "#1aac9a", "#ff9845", "#6dc8ec",
];

fn radar_svg(r: &Radar, lo: f64, hi: f64) -> Diagram {
    let width = 720u32;
    let legend_rows = if r.legend {
        22 + 18 * (r.curves.len() as u32)
    } else {
        0
    };
    let height = (470 + legend_rows).min(1200) as u32;
    let cx = (width as f64) / 2.0;
    let cy = 250.0;
    let radius = 175.0;
    let n = r.axes.len();
    let point = |i: usize, t: f64| -> (f64, f64) {
        let a = -std::f64::consts::FRAC_PI_2 - (i as f64) * std::f64::consts::TAU / (n as f64);
        (cx + radius * t * a.cos(), cy + radius * t * a.sin())
    };
    let scale = |v: f64| ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    let ticks = r.ticks.unwrap_or(5);
    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-mermaid-kind=\"radar\" font-family=\"sans-serif\" font-size=\"12\">"
    ));
    if let Some(title) = &r.title {
        s.push_str(&format!("<title>{}</title>", esc(title)));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"28\" text-anchor=\"middle\" font-size=\"16\" data-kind=\"title\">{}</text>",
            num(cx),
            esc(title)
        ));
    }
    for level in 1..=ticks {
        let t = (level as f64) / (ticks as f64);
        if r.graticule.as_deref() == Some("polygon") {
            let pts: Vec<String> = (0..n)
                .map(|i| {
                    let (x, y) = point(i, t);
                    format!("{},{}", num(x), num(y))
                })
                .collect();
            s.push_str(&format!(
                "<polygon points=\"{}\" fill=\"none\" stroke=\"#dddddd\" data-kind=\"graticule\" data-level=\"{}\"/>",
                pts.join(" "),
                level
            ));
        } else {
            s.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"none\" stroke=\"#dddddd\" data-kind=\"graticule-ring\" data-level=\"{}\"/>",
                num(cx), num(cy), num(radius * t), level
            ));
        }
        let (lx, ly) = point(0, t);
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" fill=\"#888888\" font-size=\"10\" data-kind=\"tick-label\">{}</text>",
            num(lx + 4.0),
            num(ly - 3.0),
            esc(&value_text(lo + t * (hi - lo)))
        ));
    }
    for (i, (id, label)) in r.axes.iter().enumerate() {
        let (x, y) = point(i, 1.0);
        s.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#bbbbbb\" data-kind=\"axis\" data-axis=\"{}\"/>",
            num(cx), num(cy), num(x), num(y), esc(id)
        ));
        let (tx, ty) = point(i, 1.12);
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#333333\" data-kind=\"axis-label\" data-axis=\"{}\">{}</text>",
            num(tx), num(ty + 4.0), esc(id), esc(label)
        ));
    }
    for (ci, (id, label, values)) in r.curves.iter().enumerate() {
        let color = RADAR_COLORS[ci % RADAR_COLORS.len()];
        let pts: Vec<String> = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (x, y) = point(i, scale(*v));
                format!("{},{}", num(x), num(y))
            })
            .collect();
        s.push_str(&format!(
            "<polygon points=\"{}\" fill=\"{color}\" fill-opacity=\"0.25\" stroke=\"{color}\" stroke-width=\"2\" data-kind=\"curve\" data-curve=\"{}\" data-label=\"{}\"/>",
            pts.join(" "),
            esc(id),
            esc(label)
        ));
        for (i, v) in values.iter().enumerate() {
            let (x, y) = point(i, scale(*v));
            s.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"4\" fill=\"{color}\" data-kind=\"point\" data-curve=\"{}\" data-axis=\"{}\" data-value=\"{}\"/>",
                num(x),
                num(y),
                esc(id),
                esc(&r.axes[i].0),
                value_text(*v)
            ));
        }
    }
    if r.legend {
        let mut y = (height as f64) - 10.0 - (r.curves.len() as f64 - 1.0) * 18.0;
        for (ci, (id, label, _)) in r.curves.iter().enumerate() {
            let color = RADAR_COLORS[ci % RADAR_COLORS.len()];
            s.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"12\" height=\"12\" fill=\"{color}\" data-kind=\"legend-swatch\" data-curve=\"{}\"/>",
                num(cx - 120.0),
                num(y - 10.0),
                esc(id)
            ));
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" data-kind=\"legend-label\" data-curve=\"{}\">{}</text>",
                num(cx - 102.0),
                num(y),
                esc(id),
                esc(label)
            ));
            y += 18.0;
        }
    }
    s.push_str("</svg>");
    Diagram {
        svg: s,
        width,
        height,
    }
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    let (header, body) = source.split_once('\n').ok_or("Missing Mermaid plot body")?;
    match header.trim().trim_end_matches(';') {
        "treemap" | "treemap-beta" => render_treemap(body),
        "radar" | "radar-beta" => render_radar(body),
        _ => Err("Unsupported Mermaid diagram type"),
    }
}
