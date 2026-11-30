use super::Diagram;

const MAX_ELEMENTS: usize = 256;
const PALETTE: [&str; 8] = [
    "#1f77b4", "#ff7f0e", "#2ca02c", "#d62728", "#9467bd", "#8c564b", "#e377c2", "#17becf",
];

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(character),
        }
    }
    out
}

fn number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{}", value)
    }
}

fn document(width: f64, height: f64, label: &str, body: &str) -> Result<Diagram, &'static str> {
    let w = width.ceil().max(1.0);
    let h = height.ceil().max(1.0);
    if !(w.is_finite() && h.is_finite()) || w * h > 16_000_000.0 {
        return Err("Diagram exceeds the pixel limit");
    }
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\" role=\"img\" aria-label=\"{}\">{}{}</svg>",
        number(w),
        number(h),
        number(w),
        number(h),
        escape(label),
        "<title>".to_owned() + &escape(label) + "</title>",
        body
    );
    Ok(Diagram {
        svg,
        width: w as u32,
        height: h as u32,
    })
}

fn take_title(rest: &mut String, title: &mut String, has_title: &mut bool) -> bool {
    let trimmed = rest.trim_start();
    if trimmed == "title" || trimmed.starts_with("title ") {
        if *has_title {
            return false;
        }
        *title = trimmed[5..].trim().to_owned();
        *has_title = true;
        true
    } else {
        false
    }
}

struct Slice {
    label: String,
    value: f64,
}

fn parse_pie(source: &str) -> Result<Diagram, &'static str> {
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let header = lines.next().ok_or("Empty pie diagram")?;
    let mut rest = header
        .strip_prefix("pie")
        .ok_or("Not a pie diagram")?
        .trim()
        .to_owned();
    if rest.ends_with(';') {
        rest.pop();
    }
    let mut show_data = false;
    if let Some(after) = rest.strip_prefix("showData") {
        show_data = true;
        rest = after.trim_start().to_owned();
    }
    let mut title = String::new();
    let mut has_title = false;
    if !rest.is_empty() && !take_title(&mut rest, &mut title, &mut has_title) {
        return Err("Unsupported pie header syntax");
    }
    let mut slices: Vec<Slice> = Vec::new();
    for line in lines {
        if take_title(&mut line.to_owned(), &mut title, &mut has_title) {
            continue;
        }
        if line.split_ascii_whitespace().next() == Some("click") {
            return Err("Unsupported pie click directive");
        }
        let (raw_label, raw_value) = line.rsplit_once(':').ok_or("Malformed pie data row")?;
        let raw_label = raw_label.trim();
        let label = if raw_label.starts_with('"') {
            let inner = raw_label
                .strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'))
                .ok_or("Unterminated quoted pie label")?;
            if inner.contains('"') {
                return Err("Invalid escape in pie label");
            }
            inner.to_owned()
        } else {
            raw_label.to_owned()
        };
        if label.is_empty() {
            return Err("Empty pie label");
        }
        let value: f64 = raw_value.trim().parse().map_err(|_| "Invalid pie value")?;
        if !value.is_finite() || value <= 0.0 {
            return Err("Pie values must be positive finite numbers");
        }
        if slices.len() >= MAX_ELEMENTS {
            return Err("Pie diagram exceeds the element limit");
        }
        slices.push(Slice { label, value });
    }
    if slices.is_empty() {
        return Err("Pie diagram has no data");
    }
    let total: f64 = slices.iter().map(|slice| slice.value).sum();
    if !total.is_finite() || total <= 0.0 {
        return Err("Pie total is not finite");
    }

    let radius = 110.0_f64;
    let legend_row = 24.0;
    let width = 2.0 * radius + 60.0 + 200.0;
    let title_height = if has_title { 40.0 } else { 0.0 };
    let height =
        title_height + (2.0 * radius + 40.0).max(slices.len() as f64 * legend_row + 30.0) + 20.0;
    let cx = 40.0 + radius;
    let cy = title_height + 20.0 + radius;
    let mut body = String::new();
    if has_title {
        body.push_str(&format!(
            "<text x=\"{}\" y=\"28\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"20\" font-weight=\"bold\" fill=\"#1a1a1a\">{}</text>",
            number(width / 2.0),
            escape(&title)
        ));
    }
    let mut angle = -90.0_f64;
    for (index, slice) in slices.iter().enumerate() {
        let sweep = slice.value / total * 360.0;
        let color = PALETTE[index % PALETTE.len()];
        let fill = if slice.value == total {
            format!(
                "M {} {} m {} 0 a {r} {r} 0 1 0 {} 0 a {r} {r} 0 1 0 {} 0 Z",
                number(cx),
                number(cy),
                number(-radius),
                number(2.0 * radius),
                number(-2.0 * radius),
                r = number(radius)
            )
        } else {
            let start = angle.to_radians();
            let end = (angle + sweep).to_radians();
            let x1 = cx + radius * f64::cos(start);
            let y1 = cy + radius * f64::sin(start);
            let x2 = cx + radius * f64::cos(end);
            let y2 = cy + radius * f64::sin(end);
            let large = if sweep > 180.0 { 1 } else { 0 };
            format!(
                "M {} {} L {} {} A {} {} 0 {} 1 {} {} Z",
                number(cx),
                number(cy),
                number(x1),
                number(y1),
                number(radius),
                number(radius),
                large,
                number(x2),
                number(y2)
            )
        };
        body.push_str(&format!(
            "<path d=\"{fill}\" fill=\"{color}\" stroke=\"#ffffff\" stroke-width=\"1\" data-value=\"{}\" role=\"graphics-symbol\" aria-label=\"{}\"/>",
            escape(&number(slice.value)),
            escape(&format!("{} {}", slice.label, number(slice.value)))
        ));
        angle += sweep;
    }
    let legend_x = 40.0 + 2.0 * radius + 30.0;
    for (index, slice) in slices.iter().enumerate() {
        let y = title_height + 30.0 + index as f64 * legend_row;
        let color = PALETTE[index % PALETTE.len()];
        body.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"14\" height=\"14\" fill=\"{color}\"/>",
            number(legend_x),
            number(y)
        ));
        let shown = if show_data {
            format!("{}: {}", slice.label, number(slice.value))
        } else {
            slice.label.clone()
        };
        body.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"14\" fill=\"#1a1a1a\">{}</text>",
            number(legend_x + 22.0),
            number(y + 12.0),
            escape(&shown)
        ));
    }
    document(
        width,
        height,
        &if has_title {
            title
        } else {
            "Pie chart".to_owned()
        },
        &body,
    )
}

struct Period {
    label: String,
    events: Vec<String>,
}

struct Block {
    section: Option<String>,
    periods: Vec<Period>,
}

fn parse_blocks(source: &str, kind: &str) -> Result<(String, bool, Vec<Block>), &'static str> {
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let header = lines.next().ok_or("Empty diagram")?;
    let head = header.split(';').next().unwrap_or("").trim();
    if head != kind {
        return Err("Unexpected diagram header");
    }
    let mut title = String::new();
    let mut has_title = false;
    let mut blocks: Vec<Block> = Vec::new();
    let mut current: Option<Period> = None;
    let mut element_count = 0usize;
    for line in lines {
        let mut rest = line.to_owned();
        if take_title(&mut rest, &mut title, &mut has_title) {
            continue;
        }
        if line.split_ascii_whitespace().next() == Some("click") {
            return Err("Unsupported click directive");
        }
        if let Some(name) = line.strip_prefix("section").map(str::trim) {
            if name.is_empty() {
                return Err("Empty section name");
            }
            if let Some(period) = current.take() {
                blocks
                    .last_mut()
                    .ok_or("Unattached timeline period")?
                    .periods
                    .push(period);
            }
            if blocks.len() >= MAX_ELEMENTS {
                return Err("Diagram exceeds the element limit");
            }
            blocks.push(Block {
                section: Some(name.to_owned()),
                periods: Vec::new(),
            });
            continue;
        }
        let parts: Vec<String> = line.split(':').map(|part| part.trim().to_owned()).collect();
        if parts.len() < 2 {
            return Err("Malformed diagram row");
        }
        let period_label = parts[0].clone();
        let events: Vec<String> = parts[1..]
            .iter()
            .filter(|event| !event.is_empty())
            .cloned()
            .collect();
        if period_label.is_empty() {
            let period = current.as_mut().ok_or("Event without a period")?;
            if events.is_empty() {
                return Err("Empty timeline event");
            }
            element_count += events.len();
            if element_count >= MAX_ELEMENTS {
                return Err("Diagram exceeds the element limit");
            }
            period.events.extend(events);
        } else {
            if let Some(period) = current.take() {
                blocks
                    .last_mut()
                    .ok_or("Unattached timeline period")?
                    .periods
                    .push(period);
            }
            if blocks.is_empty() {
                blocks.push(Block {
                    section: None,
                    periods: Vec::new(),
                });
            }
            element_count += 1 + events.len().max(1);
            if element_count >= MAX_ELEMENTS {
                return Err("Diagram exceeds the element limit");
            }
            current = Some(Period {
                label: period_label,
                events,
            });
        }
    }
    if let Some(period) = current.take() {
        blocks
            .last_mut()
            .ok_or("Unattached timeline period")?
            .periods
            .push(period);
    }
    if blocks.iter().all(|block| block.periods.is_empty()) {
        return Err("Diagram has no entries");
    }
    Ok((title, has_title, blocks))
}

fn parse_timeline(source: &str) -> Result<Diagram, &'static str> {
    let (title, has_title, blocks) = parse_blocks(source, "timeline")?;
    let row_height = 34.0;
    let section_height = 30.0;
    let mut total_rows = 0.0;
    for block in &blocks {
        if block.section.is_some() {
            total_rows += section_height;
        }
        for period in &block.periods {
            total_rows += row_height * (1 + period.events.len()) as f64;
        }
    }
    let title_height = if has_title { 40.0 } else { 0.0 };
    let width = 720.0;
    let height = title_height + total_rows + 60.0;
    let axis_x = 120.0;
    let mut body = String::new();
    if has_title {
        body.push_str(&format!(
            "<text x=\"{}\" y=\"28\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"20\" font-weight=\"bold\" fill=\"#1a1a1a\">{}</text>",
            number(width / 2.0),
            escape(&title)
        ));
    }
    let top = title_height + 30.0;
    let bottom = height - 20.0;
    body.push_str(&format!(
        "<line x1=\"{x}\" y1=\"{top}\" x2=\"{x}\" y2=\"{bottom}\" stroke=\"#888888\" stroke-width=\"2\"/>",
        x = number(axis_x),
        top = number(top),
        bottom = number(bottom)
    ));
    let mut y = top;
    for block in &blocks {
        if let Some(section) = &block.section {
            body.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"15\" font-weight=\"bold\" fill=\"#333333\">{}</text>",
                number(axis_x + 30.0),
                number(y + 18.0),
                escape(section)
            ));
            y += section_height;
        }
        for period in &block.periods {
            body.push_str(&format!(
                "<circle cx=\"{axis_x}\" cy=\"{cy}\" r=\"6\" fill=\"#1f77b4\"/>",
                axis_x = number(axis_x),
                cy = number(y + 12.0)
            ));
            body.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" font-family=\"sans-serif\" font-size=\"14\" font-weight=\"bold\" fill=\"#1a1a1a\">{}</text>",
                number(axis_x - 16.0),
                number(y + 17.0),
                escape(&period.label)
            ));
            for event in &period.events {
                body.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#444444\">{}</text>",
                    number(axis_x + 30.0),
                    number(y + 17.0),
                    escape(event)
                ));
                y += row_height;
            }
            if period.events.is_empty() {
                y += row_height;
            }
        }
    }
    document(
        width,
        height,
        &if has_title {
            title
        } else {
            "Timeline".to_owned()
        },
        &body,
    )
}

struct JourneyTask {
    name: String,
    score: u32,
    actors: Vec<String>,
}

struct JourneySection {
    name: String,
    tasks: Vec<JourneyTask>,
}

fn parse_journey(source: &str) -> Result<Diagram, &'static str> {
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let header = lines.next().ok_or("Empty journey diagram")?;
    let head = header.split(';').next().unwrap_or("").trim();
    if head != "journey" {
        return Err("Not a journey diagram");
    }
    let mut title = String::new();
    let mut has_title = false;
    let mut sections: Vec<JourneySection> = Vec::new();
    let mut task_count = 0usize;
    for line in lines {
        let mut rest = line.to_owned();
        if take_title(&mut rest, &mut title, &mut has_title) {
            continue;
        }
        if line.split_ascii_whitespace().next() == Some("click") {
            return Err("Unsupported journey click directive");
        }
        if let Some(name) = line.strip_prefix("section").map(str::trim) {
            if name.is_empty() {
                return Err("Empty journey section");
            }
            if sections.len() >= MAX_ELEMENTS {
                return Err("Journey exceeds the element limit");
            }
            sections.push(JourneySection {
                name: name.to_owned(),
                tasks: Vec::new(),
            });
            continue;
        }
        let parts: Vec<&str> = line.split(':').map(str::trim).collect();
        if parts.len() != 3 {
            return Err("Malformed journey task");
        }
        let section = sections
            .last_mut()
            .ok_or("Journey task outside of a section")?;
        let score: u32 = parts[1].parse().map_err(|_| "Invalid journey score")?;
        if !(1..=5).contains(&score) {
            return Err("Journey score must be between 1 and 5");
        }
        let actors: Vec<String> = parts[2]
            .split(',')
            .map(str::trim)
            .filter(|actor| !actor.is_empty())
            .map(str::to_owned)
            .collect();
        if actors.is_empty() || parts[0].is_empty() {
            return Err("Journey task needs a name and actors");
        }
        task_count += 1;
        if task_count > MAX_ELEMENTS {
            return Err("Journey exceeds the element limit");
        }
        section.tasks.push(JourneyTask {
            name: parts[0].to_owned(),
            score,
            actors,
        });
    }
    if sections.is_empty() || task_count == 0 {
        return Err("Journey diagram has no tasks");
    }

    let row_height = 44.0;
    let section_height = 30.0;
    let title_height = if has_title { 40.0 } else { 0.0 };
    let height = title_height
        + 40.0
        + sections.len() as f64 * section_height
        + task_count as f64 * row_height
        + 30.0;
    let width = 760.0;
    let dots_x = 470.0;
    let mut body = String::new();
    if has_title {
        body.push_str(&format!(
            "<text x=\"{}\" y=\"28\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"20\" font-weight=\"bold\" fill=\"#1a1a1a\">{}</text>",
            number(width / 2.0),
            escape(&title)
        ));
    }
    body.push_str(&format!(
        "<text x=\"40\" y=\"{}\" font-family=\"sans-serif\" font-size=\"13\" font-weight=\"bold\" fill=\"#555555\">Task</text>",
        number(title_height + 24.0)
    ));
    body.push_str(&format!(
        "<text x=\"{dots_x}\" y=\"{y}\" font-family=\"sans-serif\" font-size=\"13\" font-weight=\"bold\" fill=\"#555555\">Score</text>",
        dots_x = number(dots_x),
        y = number(title_height + 24.0)
    ));
    body.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"13\" font-weight=\"bold\" fill=\"#555555\">Actors</text>",
        number(dots_x + 130.0),
        number(title_height + 24.0)
    ));
    let mut y = title_height + 40.0;
    for section in &sections {
        body.push_str(&format!(
            "<rect x=\"30\" y=\"{y}\" width=\"{w}\" height=\"{section_height}\" fill=\"#eef2f7\"/>",
            y = number(y),
            w = number(width - 60.0),
            section_height = number(section_height)
        ));
        body.push_str(&format!(
            "<text x=\"40\" y=\"{}\" font-family=\"sans-serif\" font-size=\"14\" font-weight=\"bold\" fill=\"#2c3e50\">{}</text>",
            number(y + 20.0),
            escape(&section.name)
        ));
        y += section_height;
        for task in &section.tasks {
            body.push_str(&format!(
                "<g data-score=\"{}\" role=\"graphics-symbol\" aria-label=\"{}\">",
                task.score,
                escape(&format!(
                    "{} score {} actors {}",
                    task.name,
                    task.score,
                    task.actors.join(", ")
                ))
            ));
            body.push_str(&format!(
                "<text x=\"40\" y=\"{}\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#1a1a1a\">{}</text>",
                number(y + 26.0),
                escape(&task.name)
            ));
            for dot in 1..=5u32 {
                let filled = dot <= task.score;
                body.push_str(&format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"7\" fill=\"{}\" stroke=\"#7f8c8d\" stroke-width=\"1\"/>",
                    number(dots_x + (dot as f64 - 1.0) * 22.0),
                    number(y + 22.0),
                    if filled { "#f1c40f" } else { "#ffffff" }
                ));
            }
            body.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#1a1a1a\">{}</text>",
                number(dots_x + 130.0),
                number(y + 26.0),
                escape(&task.actors.join(", "))
            ));
            body.push_str("</g>");
            y += row_height;
        }
    }
    document(
        width,
        height,
        &if has_title {
            title
        } else {
            "User journey".to_owned()
        },
        &body,
    )
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    if source.len() > 32 * 1024 {
        return Err("Mermaid source exceeds the diagram size limit");
    }
    if source.chars().any(|character| {
        matches!(character, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
    }) {
        return Err("Invalid character in Mermaid source");
    }
    let normalized = source.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    for line in trimmed.lines() {
        let line = line.trim();
        if line.starts_with("<!") || line.starts_with("%%{") || line.starts_with("%%{{") {
            return Err("Unsupported Mermaid directive");
        }
    }
    let header = trimmed
        .split_ascii_whitespace()
        .next()
        .map(|word| word.trim_end_matches(';'));
    match header {
        Some("pie") => parse_pie(trimmed),
        Some("timeline") => parse_timeline(trimmed),
        Some("journey") => parse_journey(trimmed),
        _ => Err("Unsupported Mermaid diagram type"),
    }
}
