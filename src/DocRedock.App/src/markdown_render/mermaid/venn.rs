use std::{collections::BTreeMap, f64::consts::PI, fmt::Write};

use super::{escape, graph, styles, Diagram};

type Result<T> = std::result::Result<T, &'static str>;

struct Region {
    label: String,
    weight: Option<f64>,
    notes: Vec<(String, String)>,
}

fn take_name(input: &str) -> Result<(String, &str)> {
    let input = input.trim_start();
    if let Some(quoted) = input.strip_prefix('"') {
        let mut label = String::new();
        let mut characters = quoted.char_indices();
        while let Some((index, ch)) = characters.next() {
            match ch {
                '"' if !label.is_empty() => return Ok((label, &quoted[index + 1..])),
                '"' => return Err("Empty Mermaid Venn name"),
                '\\' => match characters.next() {
                    Some((_, c @ ('"' | '\\'))) => label.push(c),
                    _ => return Err("Invalid Mermaid Venn label escape"),
                },
                _ => label.push(ch),
            }
        }
        return Err("Unterminated Mermaid Venn name");
    }
    let end = input
        .find(|ch: char| ch.is_whitespace() || "[,]:".contains(ch))
        .unwrap_or(input.len());
    if end == 0 {
        return Err("Missing Mermaid Venn name");
    }
    Ok((input[..end].to_owned(), &input[end..]))
}

fn region(input: &str, default: String) -> Result<Region> {
    let (label, input) = match input.trim().strip_prefix('[') {
        Some(description) => {
            let (label, rest) = take_name(description)?;
            (
                label,
                rest.trim_start()
                    .strip_prefix(']')
                    .ok_or("Unclosed Mermaid Venn label")?,
            )
        }
        None => (default, input),
    };
    let weight = match input.trim() {
        "" => None,
        suffix => {
            let value: f64 = suffix
                .strip_prefix(':')
                .ok_or("Invalid Mermaid Venn region suffix")?
                .trim()
                .parse()
                .map_err(|_| "Invalid Mermaid Venn size")?;
            if !value.is_finite() || !(1e-8..=1e12).contains(&value) {
                return Err("Mermaid Venn size exceeds limits");
            }
            Some(value)
        }
    };
    if label.chars().count() > 120 {
        return Err("Mermaid Venn label exceeds size limit");
    }
    Ok(Region {
        label,
        weight,
        notes: Vec::new(),
    })
}

#[derive(Clone, Default)]
struct StyleEntry {
    style: styles::Style,
}

const VENN_STYLE_PROPERTIES: [&str; 6] = [
    "color",
    "fill",
    "fill-opacity",
    "opacity",
    "stroke",
    "stroke-width",
];

fn check_style_properties(style: &styles::Style) -> Result<()> {
    for property in [
        "font-family",
        "font-size",
        "font-style",
        "font-weight",
        "rx",
        "ry",
        "stroke-dasharray",
        "stroke-opacity",
    ] {
        if !style.value(property, "").is_empty() && !VENN_STYLE_PROPERTIES.contains(&property) {
            return Err("Unsupported Mermaid Venn style property");
        }
    }
    Ok(())
}

fn style_targets(input: &str) -> Result<(Vec<String>, &str)> {
    let mut names = Vec::new();
    let mut tail = input;
    loop {
        let (name, rest) = take_name(tail)?;
        names.push(name);
        let rest = rest.trim_start();
        match rest.strip_prefix(',') {
            Some(rest) => tail = rest,
            None => return Ok((names, rest)),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Point {
    x: f64,
    y: f64,
}
#[derive(Clone, Copy)]
struct Circle {
    point: Point,
    radius: f64,
}

fn draw_circle(svg: &mut String, circle: Circle, paint: &str) {
    write!(
        svg,
        r#"<circle cx="{:.5}" cy="{:.5}" r="{:.5}" {paint}/>"#,
        circle.point.x, circle.point.y, circle.radius
    )
    .unwrap();
}

fn draw_clipped_circle(
    svg: &mut String,
    circles: &[Circle],
    members: &[usize],
    host: usize,
    paint: &str,
) {
    // One clipPath containing multiple circles would union them.
    for &other in members.iter().filter(|&&member| member != host) {
        write!(svg, r#"<g clip-path="url(#venn-circle-{other})">"#).unwrap();
    }
    draw_circle(svg, circles[host], paint);
    for _ in 1..members.len() {
        svg.push_str("</g>");
    }
}

fn distance(left: f64, right: f64, area: f64) -> Result<f64> {
    if area > PI * left.min(right).powi(2) * (1.0 + 1e-9) {
        return Err("Mermaid Venn intersection exceeds its set size");
    }
    let mut low = (left - right).abs();
    let mut high = left + right;
    for _ in 0..54 {
        let mid = (low + high) / 2.0;
        let chord = (mid * mid + left * left - right * right) / (2.0 * mid);
        let height = (left * left - chord * chord).max(0.0).sqrt();
        let overlap = left * left * (chord / left).clamp(-1.0, 1.0).acos()
            + right * right * ((mid - chord) / right).clamp(-1.0, 1.0).acos()
            - mid * height;
        if overlap > area {
            low = mid;
        } else {
            high = mid;
        }
    }
    Ok((low + high) / 2.0)
}

fn best_point(circles: &[Circle], mask: u8, bounds: [f64; 4], exclusive: bool) -> (f64, Point) {
    let [left, top, right, bottom] = bounds;
    let mut best = (f64::NEG_INFINITY, Point::default());
    for row in 0..=56 {
        for column in 0..=56 {
            let point = Point {
                x: left + (right - left) * f64::from(column) / 56.0,
                y: top + (bottom - top) * f64::from(row) / 56.0,
            };
            let score = circles
                .iter()
                .enumerate()
                .filter_map(|(index, circle)| {
                    let delta =
                        circle.radius - (point.x - circle.point.x).hypot(point.y - circle.point.y);
                    if mask & (1 << index) != 0 {
                        Some(delta)
                    } else {
                        exclusive.then_some(-delta)
                    }
                })
                .fold(f64::INFINITY, f64::min);
            if score > best.0 {
                best = (score, point);
            }
        }
    }
    best
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let mut lines = source.lines();
    let header = lines.next().unwrap_or("").trim().trim_end_matches(';');
    if !matches!(header, "venn" | "venn-beta") {
        return Err("Invalid Mermaid Venn header");
    }
    let mut names = Vec::new();
    let mut regions: BTreeMap<u8, Region> = BTreeMap::new();
    let mut active = 0u8;
    let mut title = None;
    let mut set_styles: BTreeMap<String, StyleEntry> = BTreeMap::new();
    let mut union_styles: BTreeMap<u8, StyleEntry> = BTreeMap::new();
    let mut note_styles: BTreeMap<String, StyleEntry> = BTreeMap::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let (command, input) = line
            .split_once(char::is_whitespace)
            .ok_or("Invalid Mermaid Venn statement")?;
        match command {
            "title" => {
                let label = input.trim();
                let label = label
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or(label);
                if label.chars().count() > 120 || title.replace(label).is_some() {
                    return Err("Invalid Mermaid Venn title");
                }
            }
            "set" => {
                let (name, tail) = take_name(input)?;
                if names.contains(&name) || names.len() == 3 {
                    return Err("Mermaid Venn supports up to three distinct sets");
                }
                active = 1 << names.len();
                regions.insert(active, region(tail, name.clone())?);
                names.push(name);
            }
            "union" => {
                let mut tail = input;
                let mut mask = 0u8;
                loop {
                    let (name, rest) = take_name(tail)?;
                    let index = names
                        .iter()
                        .position(|id| *id == name)
                        .ok_or("Unknown Mermaid Venn set")?;
                    let bit = 1 << index;
                    if mask & bit != 0 {
                        return Err("Repeated set in Mermaid Venn intersection");
                    }
                    mask |= bit;
                    match rest.trim_start().strip_prefix(',') {
                        Some(rest) => tail = rest,
                        None => {
                            tail = rest;
                            break;
                        }
                    }
                }
                let overlap = region(tail, String::new())?;
                if mask.count_ones() < 2
                    || mask.count_ones() == 3 && overlap.weight.is_some()
                    || regions.insert(mask, overlap).is_some()
                {
                    return Err("Unsupported Mermaid Venn intersection");
                }
                active = mask;
            }
            "text" if raw.starts_with(char::is_whitespace) => {
                let (name, tail) = take_name(input)?;
                let note = region(tail, name.clone())?;
                let parent = regions
                    .get_mut(&active)
                    .ok_or("Unattached Mermaid Venn text")?;
                if note.weight.is_some()
                    || parent.notes.len() >= 4
                    || parent.notes.iter().any(|(id, _)| id == &name)
                {
                    return Err("Unsupported Mermaid Venn text");
                }
                parent.notes.push((name, note.label));
            }
            "style" => {
                let (targets, value) = style_targets(input)?;
                let style = styles::Style::parse(value)?;
                check_style_properties(&style)?;
                if targets.len() == 1 {
                    let name = targets[0].clone();
                    let is_set = names.iter().any(|id| *id == name);
                    let note_count = regions
                        .values()
                        .flat_map(|region| &region.notes)
                        .filter(|(id, _)| *id == name)
                        .count();
                    let entry = StyleEntry { style };
                    match (is_set, note_count) {
                        (true, 0) => set_styles
                            .entry(name)
                            .or_default()
                            .style
                            .merge(&entry.style),
                        (false, 1) => {
                            if ["fill", "fill-opacity", "stroke", "stroke-width"]
                                .iter()
                                .any(|property| !entry.style.value(property, "").is_empty())
                            {
                                return Err("Mermaid Venn text style supports color and opacity");
                            }
                            note_styles
                                .entry(name)
                                .or_default()
                                .style
                                .merge(&entry.style);
                        }
                        (false, 0) => return Err("Unknown Mermaid Venn style target"),
                        _ => return Err("Ambiguous Mermaid Venn style target"),
                    }
                } else {
                    let mut mask = 0u8;
                    for name in &targets {
                        let index = names
                            .iter()
                            .position(|id| id == name)
                            .ok_or("Unknown Mermaid Venn style target")?;
                        let bit = 1u8 << index;
                        if mask & bit != 0 {
                            return Err("Repeated set in Mermaid Venn style target");
                        }
                        mask |= bit;
                    }
                    if !regions.contains_key(&mask) {
                        return Err("Unknown Mermaid Venn style target");
                    }
                    union_styles.entry(mask).or_default().style.merge(&style);
                }
            }
            _ => return Err("Unsupported Mermaid Venn statement"),
        }
    }
    // Styles must stay unambiguous even if later statements declare another
    // set or text node with the same name.
    let count_notes = |name: &str| {
        regions
            .values()
            .flat_map(|region| &region.notes)
            .filter(|(id, _)| id == name)
            .count()
    };
    if note_styles
        .keys()
        .any(|name| names.contains(name) || count_notes(name) != 1)
        || set_styles.keys().any(|name| count_notes(name) != 0)
    {
        return Err("Ambiguous Mermaid Venn style target");
    }
    if names.is_empty() {
        return Err("Empty Mermaid Venn diagram");
    }
    let weights: Vec<_> = (0..names.len())
        .map(|index| regions[&(1 << index)].weight.unwrap_or(10.0))
        .collect();
    let max = weights.iter().copied().fold(0.0, f64::max);
    let mut circles: Vec<_> = weights
        .iter()
        .map(|weight| Circle {
            point: Point::default(),
            radius: (weight / max).sqrt() * 125.0,
        })
        .collect();
    let pair = |a: usize, b: usize| {
        let key = (1 << a) | (1 << b);
        let left = circles[a].radius;
        let right = circles[b].radius;
        if regions.contains_key(&key) || regions.contains_key(&7) {
            let weight = regions
                .get(&key)
                .and_then(|union| union.weight)
                .unwrap_or(weights[a].min(weights[b]) * 0.33);
            distance(left, right, weight * PI * 125.0_f64.powi(2) / max)
        } else {
            Ok(left + right + 24.0)
        }
    };
    if circles.len() >= 2 {
        let base = pair(0, 1)?;
        let third = if circles.len() == 3 {
            let left = pair(0, 2)?;
            let right = pair(1, 2)?;
            if base < 1e-6 || left + right < base - 1e-6 || (left - right).abs() > base + 1e-6 {
                return Err("Mermaid Venn intersections cannot fit on a plane");
            }
            let x = (left * left + base * base - right * right) / (2.0 * base);
            Some(Point {
                x,
                y: (left * left - x * x).max(0.0).sqrt(),
            })
        } else {
            None
        };
        circles[1].point.x = base;
        if let Some(third) = third {
            circles[2].point = third;
        }
    }
    let left = circles
        .iter()
        .map(|c| c.point.x - c.radius)
        .fold(0.0, f64::min);
    let right = circles
        .iter()
        .map(|c| c.point.x + c.radius)
        .fold(0.0, f64::max);
    let top = circles
        .iter()
        .map(|c| c.point.y - c.radius)
        .fold(0.0, f64::min);
    let bottom = circles
        .iter()
        .map(|c| c.point.y + c.radius)
        .fold(0.0, f64::max);
    let width = (right - left + 84.0).ceil() as u32;
    let height = (bottom - top + 80.0).ceil() as u32;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img" data-mermaid-kind="venn"><g font-family="sans-serif" font-size="13" transform="translate({:.2} {:.2})">"#,
        42.0 - left,
        40.0 - top
    );
    let mut region_styles: BTreeMap<u8, StyleEntry> = BTreeMap::new();
    for (name, entry) in set_styles {
        let index = names.iter().position(|id| *id == name).unwrap();
        region_styles
            .entry(1u8 << index)
            .or_default()
            .style
            .merge(&entry.style);
    }
    for (mask, entry) in union_styles {
        region_styles
            .entry(mask)
            .or_default()
            .style
            .merge(&entry.style);
    }
    if region_styles.keys().any(|mask| mask.count_ones() >= 2) {
        svg.push_str("<defs>");
        for (index, &circle) in circles.iter().enumerate() {
            write!(svg, r#"<clipPath id="venn-circle-{index}">"#).unwrap();
            draw_circle(&mut svg, circle, "");
            svg.push_str("</clipPath>");
        }
        svg.push_str("</defs>");
    }
    for (index, (&circle, color)) in circles
        .iter()
        .zip(["#2563eb", "#b45309", "#047857"])
        .enumerate()
    {
        let entry = region_styles.get(&(1u8 << index));
        let value = |key, default| entry.map_or(default, |entry| entry.style.value(key, default));
        let (fill, stroke, opacity, alpha, width) = (
            value("fill", color),
            value("stroke", color),
            value("opacity", "1"),
            value("fill-opacity", "0.17"),
            value("stroke-width", "1"),
        );
        let paint = format!(
            r#"fill="{fill}" fill-opacity="{alpha}" stroke="{stroke}" stroke-width="{width}" opacity="{opacity}" data-set="{}""#,
            index + 1
        );
        draw_circle(&mut svg, circle, &paint);
    }
    for (&mask, entry) in region_styles
        .iter()
        .filter(|(mask, _)| mask.count_ones() >= 2)
    {
        let style = &entry.style;
        let fill = style.value("fill", "none");
        let stroke = style.value("stroke", "none");
        if fill == "none" && stroke == "none" {
            continue;
        }
        let members: Vec<_> = (0..circles.len())
            .filter(|&index| mask & (1 << index) != 0)
            .collect();
        let opacity = style.value("opacity", "1");
        write!(svg, r#"<g data-union-style="{mask}" opacity="{opacity}">"#).unwrap();
        if fill != "none" {
            let alpha = style.value("fill-opacity", "1");
            let paint = format!(r#"fill="{fill}" fill-opacity="{alpha}""#);
            draw_clipped_circle(&mut svg, &circles, &members, members[0], &paint);
        }
        if stroke != "none" {
            let width = style.value("stroke-width", "1");
            let paint = format!(r#"fill="none" stroke="{stroke}" stroke-width="{width}""#);
            for &index in &members {
                draw_clipped_circle(&mut svg, &circles, &members, index, &paint);
            }
        }
        svg.push_str("</g>");
    }
    for (&mask, region) in &regions {
        let mut bounds = [left, top, right, bottom];
        for (_, circle) in circles
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
        {
            bounds[0] = bounds[0].max(circle.point.x - circle.radius);
            bounds[1] = bounds[1].max(circle.point.y - circle.radius);
            bounds[2] = bounds[2].min(circle.point.x + circle.radius);
            bounds[3] = bounds[3].min(circle.point.y + circle.radius);
        }
        let (score, mut label) = best_point(&circles, mask, bounds, true);
        if score <= 0.0 {
            let (included_score, point) = best_point(&circles, mask, bounds, false);
            if included_score <= 0.0 {
                return Err("Mermaid Venn intersection has no visible area");
            }
            label = point;
        }
        let default_style = styles::Style::default();
        let region_style = region_styles
            .get(&mask)
            .map_or(&default_style, |entry| &entry.style);
        let mut lines: Vec<(&str, &styles::Style, &str)> = Vec::new();
        for text in graph::wrap(&region.label) {
            lines.push((text, region_style, "1"));
        }
        for (id, note) in &region.notes {
            let note_style = note_styles
                .get(id)
                .map_or(&default_style, |entry| &entry.style);
            for text in graph::wrap(note) {
                lines.push((text, note_style, note_style.value("opacity", "1")));
            }
        }
        let opacity = region_style.value("opacity", "");
        if opacity.is_empty() {
            write!(svg, r#"<g data-region="{mask}">"#).unwrap();
        } else {
            write!(svg, r#"<g data-region="{mask}" opacity="{opacity}">"#).unwrap();
        }
        for (index, (text, style, opacity)) in lines.iter().enumerate() {
            write!(
                svg,
                r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" opacity="{opacity}" {}>"#,
                label.x,
                label.y + 4.0 + 14.0 * (index as f64 - (lines.len() - 1) as f64 / 2.0),
                style.text("#172554")
            )
            .unwrap();
            escape(&mut svg, text);
            svg.push_str("</text>");
        }
        svg.push_str("</g>");
    }
    svg.push_str("</g></svg>");
    let diagram = Diagram { svg, width, height };
    match title {
        Some(title) => super::titled(diagram, title),
        None => Ok(diagram),
    }
}
