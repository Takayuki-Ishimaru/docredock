use super::Diagram;

const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_PIXELS: u64 = 16_000_000;
const MAX_LABEL_CHARS: usize = 64;

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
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

fn plot_number(text: &str) -> Result<f64, &'static str> {
    let text = text.trim();
    let value: f64 = text.parse().map_err(|_| "Invalid Mermaid plot value")?;
    if value == 0.0 {
        let significand = text.split(['e', 'E']).next().unwrap_or_default();
        if significand.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
            return Err("Mermaid plot value underflows the supported numeric range");
        }
    } else if !(1.0e-100..=1.0e100).contains(&value.abs()) {
        return Err("Mermaid plot value exceeds the supported numeric range");
    }
    Ok(value)
}

fn label_number(value: f64, step: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    if step == 0.0 {
        return value.to_string();
    }
    let step_power = step.abs().log10().floor();
    let decimal_places = (1.0 - step_power).clamp(0.0, 16.0) as usize;
    let trim_decimal = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text.to_string()
        }
    };
    if !(0.0001..1.0e9).contains(&value.abs()) || decimal_places == 16 {
        let digits = (value.abs().log10().floor() - step_power + 1.0).clamp(0.0, 16.0) as usize;
        let scientific = format!("{value:.digits$e}");
        let (significand, exponent) = scientific.split_once('e').unwrap();
        format!("{}e{exponent}", trim_decimal(significand))
    } else {
        trim_decimal(&format!("{value:.decimal_places$}"))
    }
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

fn parse_values(inner: &str) -> Result<Vec<f64>, &'static str> {
    let parts = split_list(inner);
    if parts.is_empty() || (parts.len() == 1 && parts[0].trim().is_empty()) {
        return Err("Empty data series");
    }
    let mut vals = Vec::with_capacity(parts.len());
    for p in &parts {
        vals.push(plot_number(p)?);
    }
    Ok(vals)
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

struct AxisDef {
    title: Option<String>,
    categories: Option<Vec<String>>,
    range: Option<(f64, f64)>,
}

fn parse_axis(rest: &str) -> Result<AxisDef, &'static str> {
    let mut def = AxisDef {
        title: None,
        categories: None,
        range: None,
    };
    let mut rest = rest.trim();
    if let Some((title, tail)) = quoted_prefix(rest)? {
        def.title = Some(title);
        rest = tail;
    } else if let Some(bstart) = rest.find('[') {
        let head = rest[..bstart].trim();
        if !head.is_empty() {
            def.title = Some(decode_quoted(head)?);
        }
        rest = &rest[bstart..];
    }
    if rest.starts_with('[') {
        let (inner, after) = bracket_body(rest).ok_or("Invalid category axis list")?;
        if !after.is_empty() {
            return Err("Unexpected syntax after category axis list");
        }
        let mut cats: Vec<String> = Vec::new();
        for p in split_list(inner) {
            cats.push(decode_quoted(p.trim())?);
        }
        if cats.is_empty() || cats.iter().any(|c| c.trim().is_empty()) {
            return Err("Empty category label on axis");
        }
        def.categories = Some(cats);
        return Ok(def);
    } else if let Some(pos) = rest.find("-->") {
        let head = rest[..pos].trim();
        let (title_part, lo_hi) = match (def.title.is_some(), head.rfind(char::is_whitespace)) {
            (false, Some(i)) => (head[..i].trim(), head[i + 1..].trim()),
            _ => ("", head),
        };
        let lo = plot_number(lo_hi)?;
        let hi = plot_number(&rest[pos + 3..])?;
        if lo >= hi {
            return Err("Axis range minimum must be below maximum");
        }
        def.range = Some((lo, hi));
        if !title_part.is_empty() {
            def.title = Some(decode_quoted(title_part)?);
        }
        return Ok(def);
    }
    if !rest.is_empty() {
        if def.title.is_some() {
            return Err("Unexpected syntax after axis title");
        }
        def.title = Some(decode_quoted(rest)?);
    }
    Ok(def)
}

fn nice_bound(v: f64, up: bool) -> f64 {
    if v == 0.0 {
        return 0.0;
    }
    let mag = v.abs();
    let exp = mag.log10().floor();
    let pow = 10f64.powf(exp);
    let frac = mag / pow;
    let steps = [1.0, 2.0, 5.0, 10.0];
    let want_up = (v > 0.0) == up;
    let n = if want_up {
        *steps.iter().find(|s| frac <= **s).unwrap_or(&10.0)
    } else {
        *steps.iter().rev().find(|s| frac >= **s).unwrap_or(&1.0)
    };
    let r = n * pow;
    if v > 0.0 {
        r
    } else {
        -r
    }
}

fn render_xy(body: &str) -> Result<Diagram, &'static str> {
    let mut title: Option<String> = None;
    let mut xaxis: Option<AxisDef> = None;
    let mut yaxis: Option<AxisDef> = None;
    let mut horizontal = false;
    let mut bars: Vec<Vec<f64>> = Vec::new();
    let mut lines: Vec<Vec<f64>> = Vec::new();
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
                if rest.is_empty() {
                    return Err("Empty chart title");
                }
                title = Some(decode_quoted(rest)?);
            }
            "x-axis" => {
                if xaxis.is_some() {
                    return Err("Duplicate x-axis definition");
                }
                xaxis = Some(parse_axis(rest)?);
            }
            "y-axis" => {
                if yaxis.is_some() {
                    return Err("Duplicate y-axis definition");
                }
                let axis = parse_axis(rest)?;
                if axis.categories.is_some() {
                    return Err("Mermaid y-axis requires a numeric scale");
                }
                yaxis = Some(axis);
            }
            "horizontal" => horizontal = true,
            "vertical" => horizontal = false,
            "bar" | "line" => {
                let (inner, after) = bracket_body(rest).ok_or("Missing data list for series")?;
                if !after.is_empty() {
                    return Err("Unexpected tokens after data list");
                }
                let vals = parse_values(inner)?;
                if kw == "bar" {
                    bars.push(vals);
                } else {
                    lines.push(vals);
                }
            }
            _ => return Err("Unsupported xychart directive"),
        }
    }
    let series: Vec<&Vec<f64>> = bars.iter().chain(lines.iter()).collect();
    if series.is_empty() {
        return Err("Chart requires at least one data series");
    }
    let n = series.iter().map(|s| s.len()).max().unwrap();
    for s in &series {
        if s.len() != n {
            return Err("Data series lengths must match");
        }
    }
    let xa = xaxis.unwrap_or(AxisDef {
        title: None,
        categories: None,
        range: None,
    });
    if let Some(cats) = &xa.categories {
        if cats.len() != n {
            return Err("Data series length must match x-axis categories");
        }
    }
    let all: Vec<f64> = series.iter().flat_map(|s| s.iter().copied()).collect();
    let (ylo, yhi) = match yaxis.as_ref().and_then(|y| y.range) {
        Some(r) => r,
        None => {
            let lo = nice_bound(
                all.iter().cloned().fold(f64::INFINITY, f64::min).min(0.0),
                false,
            );
            let hi = nice_bound(
                all.iter()
                    .cloned()
                    .fold(f64::NEG_INFINITY, f64::max)
                    .max(0.0),
                true,
            );
            if lo == hi {
                (-1.0, 1.0)
            } else {
                (lo, hi)
            }
        }
    };
    if ylo >= yhi {
        return Err("Axis range minimum must be below maximum");
    }
    let cats = xa.categories.clone().unwrap_or_else(|| {
        let (l, h) = xa.range.unwrap_or((0.0, n.saturating_sub(1) as f64));
        let denom = if n > 1 { (n - 1) as f64 } else { 1.0 };
        let step = (h - l) / denom;
        (0..n)
            .map(|i| label_number(step.mul_add(i as f64, l), step))
            .collect()
    });
    Ok(xy_svg(
        horizontal,
        title.as_deref(),
        xa.title.as_deref(),
        yaxis.as_ref().and_then(|y| y.title.as_deref()),
        ylo,
        yhi,
        &cats,
        &bars,
        &lines,
    ))
}

fn clip_segment(first: f64, last: f64, low: f64, high: f64) -> Option<[(f64, f64); 2]> {
    if first.max(last) < low || first.min(last) > high {
        return None;
    }
    if first == last {
        return Some([(0.0, first), (1.0, last)]);
    }
    let delta = last - first;
    let a = (low - first) / delta;
    let b = (high - first) / delta;
    let start = a.min(b).max(0.0);
    let end = a.max(b).min(1.0);
    Some([start, end].map(|fraction| {
        let value = first * (1.0 - fraction) + last * fraction;
        (fraction, value.clamp(low, high))
    }))
}

fn xy_svg(
    horizontal: bool,
    title: Option<&str>,
    x_title: Option<&str>,
    y_title: Option<&str>,
    ylo: f64,
    yhi: f64,
    cats: &[String],
    bars: &[Vec<f64>],
    lines: &[Vec<f64>],
) -> Diagram {
    let n = cats.len();
    let (plot_w, plot_h) = if horizontal {
        (560.0f64, 380.0f64)
    } else {
        (640.0f64, 360.0f64)
    };
    let (left, top) = if horizontal {
        (110.0f64, 60.0f64)
    } else {
        (80.0f64, 60.0f64)
    };
    let (right, bottom) = (24.0f64, 70.0f64);
    let width = (left + plot_w + right).round() as u32;
    let height = (top + plot_h + bottom).round() as u32;
    let span = yhi - ylo;
    let band = if horizontal {
        plot_h / n as f64
    } else {
        plot_w / n as f64
    };
    let val = |v: f64| -> f64 {
        let c = v.clamp(ylo, yhi);
        if horizontal {
            left + (c - ylo) / span * plot_w
        } else {
            top + (1.0 - (c - ylo) / span) * plot_h
        }
    };
    let cat_pos = |i: usize| -> f64 {
        if horizontal {
            top + band * (i as f64 + 0.5)
        } else {
            left + band * (i as f64 + 0.5)
        }
    };
    let zero = val(0.0);
    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-mermaid-kind=\"xy-chart\" font-family=\"sans-serif\" font-size=\"12\">"
    ));
    if let Some(t) = title {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-size=\"16\" data-kind=\"title\">{}</text>",
            num(left + plot_w / 2.0),
            esc(&shorten(t, MAX_LABEL_CHARS))
        ));
    }
    for k in 0..=4 {
        let gv = ylo + span * k as f64 / 4.0;
        let p = val(gv);
        let (tx, ty, anchor, gx1, gy1, gx2, gy2) = if horizontal {
            (p, top - 8.0, "middle", p, top, p, top + plot_h)
        } else {
            (left - 8.0, p + 4.0, "end", left, p, left + plot_w, p)
        };
        s.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#dddddd\" stroke-width=\"1\"/>",
            num(gx1),
            num(gy1),
            num(gx2),
            num(gy2)
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{anchor}\" fill=\"#555555\" data-kind=\"value-tick\">{}</text>",
            num(tx),
            num(ty),
            label_number(gv, span / 4.0)
        ));
    }
    let (z1x, z1y, z2x, z2y) = if horizontal {
        (zero, top, zero, top + plot_h)
    } else {
        (left, zero, left + plot_w, zero)
    };
    s.push_str(&format!(
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#888888\" stroke-width=\"1.5\"/>",
        num(z1x),
        num(z1y),
        num(z2x),
        num(z2y)
    ));
    let bar_colors = ["#5b8ff9", "#30bf41", "#5d7092", "#f6bd16"];
    let line_colors = ["#e8684a", "#6dc8ec", "#945fb9", "#ff9845"];
    if !bars.is_empty() {
        let group = band * 0.8;
        let bw = group / bars.len() as f64;
        for (bi, series) in bars.iter().enumerate() {
            let off = -group / 2.0 + bi as f64 * bw;
            let color = bar_colors[bi % bar_colors.len()];
            for (i, v) in series.iter().enumerate() {
                let c = cat_pos(i);
                let zv = val(*v);
                let (x, y, w, h) = if horizontal {
                    (zero.min(zv), c + off, (zv - zero).abs(), bw)
                } else {
                    (c + off, zv.min(zero), bw, (zero - zv).abs())
                };
                s.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\" data-kind=\"bar\" data-series=\"{bi}\" data-value=\"{}\" data-label=\"{}\"/>",
                    num(x), num(y), num(w), num(h), v, esc(&cats[i])
                ));
            }
        }
    }
    for (li, series) in lines.iter().enumerate() {
        let color = line_colors[li % line_colors.len()];
        let mut d = String::new();
        for (i, pair) in series.windows(2).enumerate() {
            if let Some(segment) = clip_segment(pair[0], pair[1], ylo, yhi) {
                for ((fraction, value), command) in segment.into_iter().zip([" M", " L"]) {
                    let category = cat_pos(i) + fraction * band;
                    let (x, y) = if horizontal {
                        (val(value), category)
                    } else {
                        (category, val(value))
                    };
                    d.push_str(&format!("{command}{},{}", num(x), num(y)));
                }
            }
        }
        s.push_str(&format!(
            "<path d=\"{d}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2\" data-kind=\"line\" data-series=\"{li}\"/>"
        ));
        for (i, v) in series.iter().enumerate() {
            if !(ylo..=yhi).contains(v) {
                continue;
            }
            let (x, y) = if horizontal {
                (val(*v), cat_pos(i))
            } else {
                (cat_pos(i), val(*v))
            };
            s.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"3\" fill=\"{color}\" data-kind=\"point\" data-series=\"{li}\" data-value=\"{}\" data-label=\"{}\"/>",
                num(x), num(y), v, esc(&cats[i])
            ));
        }
    }
    for (i, cat) in cats.iter().enumerate() {
        let c = cat_pos(i);
        let (x, y, anchor) = if horizontal {
            (left - 8.0, c + 4.0, "end")
        } else {
            (c, top + plot_h + 18.0, "middle")
        };
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{anchor}\" fill=\"#333333\" data-kind=\"category\" data-label=\"{}\">{}</text>",
            num(x), num(y), esc(cat), esc(&shorten(cat, MAX_LABEL_CHARS))
        ));
    }
    let category_title = x_title.unwrap_or("Category");
    let value_title = y_title.unwrap_or("Value");
    let (xt, yt) = if horizontal {
        (value_title, category_title)
    } else {
        (category_title, value_title)
    };
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#333333\" data-kind=\"axis-title\">{}</text>",
        num(left + plot_w / 2.0),
        num(top + plot_h + if horizontal { 44.0 } else { 52.0 }),
        esc(&shorten(xt, MAX_LABEL_CHARS))
    ));
    s.push_str(&format!(
        "<text x=\"16\" y=\"{}\" text-anchor=\"middle\" fill=\"#333333\" transform=\"rotate(-90 16 {})\" data-kind=\"axis-title\">{}</text>",
        num(top + plot_h / 2.0),
        num(top + plot_h / 2.0),
        esc(&shorten(yt, MAX_LABEL_CHARS))
    ));
    s.push_str("</svg>");
    Diagram {
        svg: s,
        width,
        height,
    }
}

fn render_quadrant(body: &str) -> Result<Diagram, &'static str> {
    let mut title: Option<String> = None;
    let mut x_caps: Option<(String, String)> = None;
    let mut y_caps: Option<(String, String)> = None;
    let mut quads: [String; 4] = std::array::from_fn(|_| String::new());
    let mut points: Vec<(String, f64, f64)> = Vec::new();
    for raw in body.lines() {
        let line = raw.trim().trim_end_matches(';').trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line.starts_with("quadrant-") {
            let (idx_s, text) = line
                .split_once(char::is_whitespace)
                .ok_or("Malformed quadrant caption")?;
            let idx: usize = idx_s
                .trim_start_matches("quadrant-")
                .parse()
                .map_err(|_| "Invalid quadrant index")?;
            if !(1..=4).contains(&idx) {
                return Err("Invalid quadrant index");
            }
            quads[idx - 1] = decode_quoted(text.trim())?;
            continue;
        }
        if line.contains("-->") && (line.starts_with("x-axis") || line.starts_with("y-axis")) {
            let (which, caps) = line.split_once("-->").ok_or("Malformed axis")?;
            let min = decode_quoted(
                which
                    .trim()
                    .trim_start_matches("x-axis")
                    .trim_start_matches("y-axis"),
            )?;
            let max = decode_quoted(caps.trim())?;
            let pair = (min, max);
            if line.starts_with('x') {
                if x_caps.is_some() {
                    return Err("Duplicate x-axis definition");
                }
                x_caps = Some(pair);
            } else {
                if y_caps.is_some() {
                    return Err("Duplicate y-axis definition");
                }
                y_caps = Some(pair);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("title") {
            let t = rest.trim();
            if t.is_empty() {
                return Err("Empty chart title");
            }
            title = Some(decode_quoted(t)?);
            continue;
        }
        if let Some(pos) = line.find(": [") {
            let label = decode_quoted(line[..pos].trim())?;
            let inner = line[pos + 2..].trim();
            let (list, after) = bracket_body(inner).ok_or("Malformed point coordinates")?;
            if !after.is_empty() {
                return Err("Unexpected tokens after point coordinates");
            }
            let parts = split_list(list);
            if parts.len() != 2 {
                return Err("Point requires exactly two coordinates");
            }
            let x = plot_number(&parts[0])?;
            let y = plot_number(&parts[1])?;
            if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                return Err("Point coordinates must be within 0 and 1");
            }
            if label.is_empty() {
                return Err("Point requires a label");
            }
            points.push((label, x, y));
            continue;
        }
        return Err("Unsupported quadrantChart directive");
    }
    let x_caps = x_caps.unwrap_or_default();
    let y_caps = y_caps.unwrap_or_default();
    Ok(quadrant_svg(
        title.as_deref(),
        &x_caps,
        &y_caps,
        &quads,
        &points,
    ))
}

fn quadrant_svg(
    title: Option<&str>,
    x_caps: &(String, String),
    y_caps: &(String, String),
    quads: &[String],
    points: &[(String, f64, f64)],
) -> Diagram {
    let side = 440.0f64;
    let (left, top) = (70.0f64, 60.0f64);
    let width = (left + side + 50.0).round() as u32;
    let height = (top + side + 80.0).round() as u32;
    let px = |v: f64| left + v * side;
    let py = |v: f64| top + (1.0 - v) * side;
    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-mermaid-kind=\"quadrant-chart\" font-family=\"sans-serif\" font-size=\"12\">"
    ));
    if let Some(t) = title {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-size=\"16\" data-kind=\"title\">{}</text>",
            num(left + side / 2.0),
            esc(&shorten(t, MAX_LABEL_CHARS))
        ));
    }
    s.push_str(&format!(
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fafafa\" stroke=\"#cccccc\" stroke-width=\"1\"/>",
        num(left), num(top), num(side), num(side)
    ));
    let midx = px(0.5);
    let midy = py(0.5);
    s.push_str(&format!(
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#bbbbbb\" stroke-dasharray=\"4 4\"/>",
        num(midx), num(top), num(midx), num(top + side)
    ));
    s.push_str(&format!(
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#bbbbbb\" stroke-dasharray=\"4 4\"/>",
        num(left), num(midy), num(left + side), num(midy)
    ));
    let quad_pos = [
        (midx + 8.0, top + 16.0, "start"),
        (midx - 8.0, top + 16.0, "end"),
        (midx - 8.0, midy - 8.0, "end"),
        (midx + 8.0, midy - 8.0, "start"),
    ];
    for (i, q) in quads.iter().enumerate() {
        if q.is_empty() {
            continue;
        }
        let (x, y, anchor) = quad_pos[i];
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{anchor}\" fill=\"#888888\" font-size=\"13\" data-kind=\"quadrant\" data-quadrant=\"{}\">{}</text>",
            num(x), num(y), i + 1, esc(&shorten(q, MAX_LABEL_CHARS))
        ));
    }
    for (label, x, y) in points {
        let (cx, cy) = (px(*x), py(*y));
        s.push_str(&format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"5\" fill=\"#5b8ff9\" data-kind=\"point\" data-x=\"{}\" data-y=\"{}\" data-label=\"{}\"/>",
            num(cx), num(cy), x, y, esc(label)
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" fill=\"#333333\" data-kind=\"point-label\" data-label=\"{}\">{}</text>",
            num(cx + 8.0), num(cy - 8.0), esc(&shorten(label, MAX_LABEL_CHARS)), esc(&shorten(label, MAX_LABEL_CHARS))
        ));
    }
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"start\" fill=\"#333333\" data-kind=\"axis-caption\">{}</text>",
        num(left), num(top + side + 24.0), esc(&shorten(&x_caps.0, MAX_LABEL_CHARS))
    ));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" fill=\"#333333\" data-kind=\"axis-caption\">{}</text>",
        num(left + side), num(top + side + 24.0), esc(&shorten(&x_caps.1, MAX_LABEL_CHARS))
    ));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" fill=\"#333333\" transform=\"rotate(-90 {} {})\" data-kind=\"axis-caption\">{}</text>",
        num(left - 40.0), num(top + side), num(left - 40.0), num(top + side), esc(&shorten(&y_caps.0, MAX_LABEL_CHARS))
    ));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"start\" fill=\"#333333\" transform=\"rotate(-90 {} {})\" data-kind=\"axis-caption\">{}</text>",
        num(left - 40.0), num(top), num(left - 40.0), num(top), esc(&shorten(&y_caps.1, MAX_LABEL_CHARS))
    ));
    s.push_str("</svg>");
    Diagram {
        svg: s,
        width,
        height,
    }
}

pub(super) fn render(source: &str) -> Result<super::Diagram, &'static str> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("Mermaid source exceeds size limit");
    }
    for c in source.chars() {
        if matches!(c, '\u{fffe}' | '\u{ffff}') {
            return Err("Invalid character in Mermaid source");
        }
    }
    let normalized = if source.contains("\r\n") {
        std::borrow::Cow::Owned(source.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(source)
    };
    if normalized
        .lines()
        .any(|line| line.trim_start().starts_with("%%{"))
    {
        return Err("Unsupported Mermaid initialization directive");
    }
    let mut offset = 0;
    for line in normalized.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("%%") {
            break;
        }
        offset += line.len();
    }
    let content = normalized[offset..].trim();
    let mut lines = content.lines();
    let header = lines.next().unwrap_or("").trim().trim_end_matches(';');
    let (kw, tail) = match header.find(char::is_whitespace) {
        Some(i) => (header[..i].trim_end_matches(';'), header[i..].trim()),
        None => (header, ""),
    };
    let mut body = String::new();
    if !tail.is_empty() {
        if tail != "horizontal" && tail != "vertical" {
            return Err("Unexpected tokens in diagram header");
        }
        body.push_str(tail);
        body.push('\n');
    }
    if let Some((_, remaining)) = content.split_once('\n') {
        body.push_str(remaining);
    }
    let diagram = match kw {
        "xychart" | "xychart-beta" => render_xy(&body)?,
        "quadrantChart" => render_quadrant(&body)?,
        _ => return Err("Unsupported Mermaid diagram type"),
    };
    if u64::from(diagram.width) * u64::from(diagram.height) > MAX_PIXELS {
        return Err("Rendered diagram exceeds size limit");
    }
    Ok(diagram)
}
