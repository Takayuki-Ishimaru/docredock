use super::{escape, Diagram};

const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_ITEMS: usize = 64;
const MAX_EDGES: usize = 24;
const MAX_LABEL_CHARS: usize = 120;
const MAX_PIXELS: u64 = 16_000_000;
const VISIBLE_CENTER: usize = 3;

const COMPLEX: usize = 0;
const COMPLICATED: usize = 1;
const CLEAR: usize = 2;
const CHAOTIC: usize = 3;
const CONFUSION: usize = 4;

struct Domain {
    name: &'static str,
    subtitle: &'static str,
    fill: &'static str,
    stroke: &'static str,
}

const DOMAINS: [Domain; 5] = [
    Domain {
        name: "Complex",
        subtitle: "Probe-Sense-Respond",
        fill: "#e8f0fb",
        stroke: "#4a76b8",
    },
    Domain {
        name: "Complicated",
        subtitle: "Sense-Analyze-Respond",
        fill: "#e9f6ea",
        stroke: "#4c9a58",
    },
    Domain {
        name: "Clear",
        subtitle: "Sense-Categorize-Respond",
        fill: "#fdf3d8",
        stroke: "#c9992c",
    },
    Domain {
        name: "Chaotic",
        subtitle: "Act-Sense-Respond",
        fill: "#fbe4e2",
        stroke: "#c0574f",
    },
    Domain {
        name: "Confusion",
        subtitle: "No pattern",
        fill: "#efe6f5",
        stroke: "#8a5fa8",
    },
];

fn domain_kw(s: &str) -> Option<usize> {
    match s {
        "complex" => Some(COMPLEX),
        "complicated" => Some(COMPLICATED),
        "clear" => Some(CLEAR),
        "chaotic" => Some(CHAOTIC),
        "confusion" => Some(CONFUSION),
        _ => None,
    }
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let mut s = format!("{:.1}", v);
    if s == "-0" {
        s = "0".to_string();
    }
    s
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

fn decode_quoted(s: &str) -> Option<String> {
    let q = s.chars().next()?;
    if q != '"' && q != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(e) if e == '"' || e == '\'' || e == '\\' => out.push(e),
                _ => return None,
            }
        } else if c == q {
            return if chars.next().is_none() {
                Some(out)
            } else {
                None
            };
        } else {
            out.push(c);
        }
    }
    None
}

struct Edge {
    from: usize,
    to: usize,
    label: Option<String>,
}

struct Model {
    title: Option<String>,
    items: [Vec<String>; 5],
    edges: Vec<Edge>,
}

fn parse(source: &str) -> Result<Model, &'static str> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("Mermaid source exceeds size limit");
    }
    let normalized = source.replace("\r\n", "\n");
    let mut lines = normalized
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"));
    let header = lines.next().unwrap_or("").trim_end_matches(';').trim();
    if header != "cynefin-beta" && header != "cynefin" {
        return Err("Invalid Cynefin header");
    }
    let mut model = Model {
        title: None,
        items: std::array::from_fn(|_| Vec::new()),
        edges: Vec::new(),
    };
    let mut current: Option<usize> = None;
    for raw in lines {
        let line = raw.trim();
        if line == "title"
            || (line.starts_with("title") && line[5..].starts_with(char::is_whitespace))
        {
            let text = line[5..].trim();
            if model.title.is_some() {
                return Err("Duplicate Cynefin title");
            }
            if text.is_empty() || text.chars().count() > 600 {
                return Err("Empty Cynefin title");
            }
            model.title = Some(text.to_owned());
        } else if line.starts_with('"') || line.starts_with('\'') {
            let item = decode_quoted(line).ok_or("Invalid Cynefin item string")?;
            let Some(dom) = current else {
                return Err("Cynefin item before domain");
            };
            if model.items.iter().map(|v| v.len()).sum::<usize>() >= MAX_ITEMS {
                return Err("Too many Cynefin items");
            }
            if item.chars().count() > 600 {
                return Err("Cynefin item label exceeds limit");
            }
            model.items[dom].push(item);
        } else if line.contains("-->") {
            parse_edge(line, &mut model)?;
        } else if let Some(dom) = domain_kw(line) {
            current = Some(dom);
        } else {
            return Err("Unknown Cynefin statement");
        }
    }
    Ok(model)
}

fn parse_edge(line: &str, model: &mut Model) -> Result<(), &'static str> {
    let mut parts = line.splitn(2, "-->");
    let from = domain_kw(parts.next().unwrap_or("").trim()).ok_or("Unknown Cynefin edge domain")?;
    let rest = parts.next().ok_or("Invalid Cynefin edge")?.trim();
    let end = rest
        .find(|c: char| c.is_whitespace() || c == ':')
        .unwrap_or(rest.len());
    let to = domain_kw(rest[..end].trim()).ok_or("Unknown Cynefin edge domain")?;
    let mut label = None;
    let tail = rest[end..].trim();
    if !tail.is_empty() {
        let tail = tail
            .strip_prefix(':')
            .ok_or("Invalid Cynefin edge syntax")?;
        label = Some(decode_quoted(tail.trim()).ok_or("Unquoted Cynefin edge label")?);
    }
    if from != to {
        if model.edges.len() >= MAX_EDGES {
            return Err("Too many Cynefin transitions");
        }
        model.edges.push(Edge { from, to, label });
    }
    Ok(())
}

fn wrap(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut curw = 0usize;
    for word in text.split_whitespace() {
        let w = word.chars().count();
        let mut word = word.to_string();
        if w > width {
            word = shorten(&word, width);
        }
        let need = if curw == 0 { w } else { curw + 1 + w };
        if need <= width {
            if curw != 0 {
                cur.push(' ');
            }
            cur.push_str(&word);
            curw = need;
        } else {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            cur = word;
            curw = w;
        }
        if lines.len() == max_lines - 1 && curw > width {
            break;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.len() > max_lines {
        let mut kept: Vec<String> = lines.drain(..max_lines - 1).collect();
        let rest = lines.join(" ");
        kept.push(shorten(&rest, width));
        lines = kept;
    }
    lines
}

fn vwave(cx: f64, y0: f64, y1: f64, amp: f64) -> String {
    let mut d = format!("M {} {}", num(cx), num(y0));
    let segs = 4;
    let h = (y1 - y0) / segs as f64;
    for i in 0..segs {
        let a = if i % 2 == 0 { amp } else { -amp };
        let y = y0 + h * (i as f64 + 1.0);
        d.push_str(&format!(
            " C {} {} {} {} {} {}",
            num(cx + a),
            num(y0 + h * (i as f64 + 0.33)),
            num(cx + a),
            num(y - h * 0.33),
            num(cx),
            num(y)
        ));
    }
    d
}

fn hwave(cy: f64, x0: f64, x1: f64, amp: f64) -> String {
    let mut d = format!("M {} {}", num(x0), num(cy));
    let segs = 4;
    let w = (x1 - x0) / segs as f64;
    for i in 0..segs {
        let a = if i % 2 == 0 { amp } else { -amp };
        let x = x0 + w * (i as f64 + 1.0);
        d.push_str(&format!(
            " C {} {} {} {} {} {}",
            num(x0 + w * (i as f64 + 0.33)),
            num(cy + a),
            num(x - w * 0.33),
            num(cy + a),
            num(x),
            num(cy)
        ));
    }
    d
}

fn cliff(cx: f64, y0: f64, y1: f64) -> String {
    let mut d = format!("M {} {}", num(cx), num(y0));
    let steps = 6;
    let h = (y1 - y0) / steps as f64;
    for i in 0..steps {
        let a = if i % 2 == 0 { 14.0 } else { -10.0 };
        let y = y0 + h * (i as f64 + 1.0);
        d.push_str(&format!(" L {} {}", num(cx + a), num(y - h * 0.5)));
        d.push_str(&format!(" L {} {}", num(cx + a * 0.4), num(y)));
    }
    d
}

fn q_height(items: &[String]) -> f64 {
    let mut h = 96.0;
    for it in items {
        h += wrap(it, 30, 2).len() as f64 * 20.0 + 4.0;
    }
    h.max(240.0)
}

fn draw(model: &Model) -> Diagram {
    let m = 40.0f64;
    let qw = 360.0;
    let gap = 150.0;
    let th = q_height(&model.items[COMPLEX]).max(q_height(&model.items[COMPLICATED]));
    let bh = q_height(&model.items[CLEAR]).max(q_height(&model.items[CHAOTIC]));
    let mut width = (2.0 * qw + gap + 2.0 * m) as u32;
    let mut height = (th + bh + 2.0 * m) as u32;
    while u64::from(width) * u64::from(height) > MAX_PIXELS {
        width = width * 9 / 10;
        height = height * 9 / 10;
    }
    let (w, h) = (width as f64, height as f64);
    let cx = w / 2.0;
    let cy = m + th;
    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {w} {h}\" data-mermaid-kind=\"cynefin\">"
    ));
    s.push_str(&format!(
        "<rect x=\"{m}\" y=\"{m}\" width=\"{}\" height=\"{}\" fill=\"#fafafa\" stroke=\"#999999\"/>",
        num(w - 2.0 * m), num(h - 2.0 * m)
    ));
    let rects = [
        (m, m, cx - m, th),
        (cx, m, w - m - cx, th),
        (cx, cy, w - m - cx, bh),
        (m, cy, cx - m, bh),
    ];
    for (i, (x, y, rw, rh)) in rects.iter().enumerate() {
        let d = [COMPLEX, COMPLICATED, CLEAR, CHAOTIC][i];
        s.push_str(&format!(
            "<g data-domain=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"2\"/>",
            DOMAINS[d].name.to_lowercase(), num(*x), num(*y), num(*rw), num(*rh),
            DOMAINS[d].fill, DOMAINS[d].stroke
        ));
        s.push_str("</g>");
    }
    s.push_str(&format!(
        "<path d=\"{}\" fill=\"none\" stroke=\"#666666\" stroke-width=\"2\"/>",
        vwave(cx, m, cy, 12.0)
    ));
    s.push_str(&format!(
        "<path d=\"{}\" fill=\"none\" stroke=\"#666666\" stroke-width=\"2\"/>",
        hwave(cy, m, cx, 10.0)
    ));
    s.push_str(&format!(
        "<path d=\"{}\" fill=\"none\" stroke=\"#666666\" stroke-width=\"2\"/>",
        hwave(cy, cx, w - m, 10.0)
    ));
    s.push_str(&format!(
        "<path d=\"{}\" fill=\"none\" stroke=\"#8a4a3f\" stroke-width=\"3\"/>",
        cliff(cx, cy, h - m)
    ));
    s.push_str("<defs><marker id=\"cyn-arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\"><path d=\"M 0 0 L 10 5 L 0 10 z\" fill=\"#333333\"/></marker></defs>");
    let anchors = [
        (COMPLEX, m + 20.0, "start", m + 34.0),
        (COMPLICATED, w - m - 20.0, "end", m + 34.0),
        (CLEAR, w - m - 20.0, "end", cy + 34.0),
        (CHAOTIC, m + 20.0, "start", cy + 34.0),
    ];
    for (d, tx, anchor, ty) in anchors {
        let dom = &DOMAINS[d];
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-size=\"20\" font-weight=\"bold\" fill=\"{}\">{}</text>",
            num(tx), num(ty), anchor, dom.stroke, esc(dom.name)));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-size=\"11\" font-style=\"italic\" fill=\"#555555\">{}</text>",
            num(tx), num(ty + 18.0), anchor, esc(dom.subtitle)));
        let mut y = ty + 46.0;
        for it in &model.items[d] {
            s.push_str(&format!("<g><title>{}</title>", esc(it)));
            for line in wrap(it, 30, 2) {
                s.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-size=\"13\" fill=\"#222222\">{}</text>",
                    num(tx), num(y), anchor, esc(&line)));
                y += 20.0;
            }
            s.push_str("</g>");
            y += 4.0;
        }
    }
    let cd = &DOMAINS[CONFUSION];
    s.push_str(&format!(
        "<g data-domain=\"confusion\"><ellipse cx=\"{}\" cy=\"{}\" rx=\"66\" ry=\"46\" fill=\"{}\" stroke=\"{}\" stroke-width=\"2\"/>",
        num(cx), num(cy), cd.fill, cd.stroke));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-size=\"15\" font-weight=\"bold\" fill=\"{}\">{}</text>",
        num(cx), num(cy - 24.0), cd.stroke, esc(cd.name)));
    let shown = model.items[CONFUSION].len().min(VISIBLE_CENTER);
    let mut y = cy - 6.0;
    for it in &model.items[CONFUSION][..shown] {
        s.push_str(&format!(
            "<g><title>{}</title><text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-size=\"12\" fill=\"#222222\">{}</text></g>",
            esc(it), num(cx), num(y), esc(&shorten(it, 16))));
        y += 15.0;
    }
    if model.items[CONFUSION].len() > shown {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-size=\"12\" font-weight=\"bold\" fill=\"{}\">+{} more</text>",
            num(cx), num(y), cd.stroke, model.items[CONFUSION].len() - shown));
    }
    s.push_str("</g>");
    let centers = [
        (m + (cx - m) / 2.0, m + th / 2.0),
        (cx + (w - m - cx) / 2.0, m + th / 2.0),
        (cx + (w - m - cx) / 2.0, cy + bh / 2.0),
        (m + (cx - m) / 2.0, cy + bh / 2.0),
        (cx, cy),
    ];
    for e in &model.edges {
        let (x1, y1) = centers[e.from];
        let (x2, y2) = centers[e.to];
        let (sx, sy, ex, ey) = if e.from == CONFUSION || e.to == CONFUSION {
            let (fx, fy) = (x2 - x1, y2 - y1);
            let len = (fx * fx + fy * fy).sqrt().max(1.0);
            let (ux, uy) = (fx / len, fy / len);
            let pad = if e.from == CONFUSION { 70.0 } else { 12.0 };
            let pad2 = if e.to == CONFUSION { 74.0 } else { 12.0 };
            (x1 + ux * pad, y1 + uy * pad, x2 - ux * pad2, y2 - uy * pad2)
        } else {
            (x1, y1, x2, y2)
        };
        let mx = (sx + ex) / 2.0;
        let my = (sy + ey) / 2.0 - (ex - sx).abs().min(60.0) * 0.25 - 14.0;
        s.push_str(&format!(
            "<g data-from=\"{}\" data-to=\"{}\"><path d=\"M {} {} Q {} {} {} {}\" fill=\"none\" stroke=\"#333333\" stroke-width=\"2\" marker-end=\"url(#cyn-arrow)\"/>",
            DOMAINS[e.from].name.to_lowercase(), DOMAINS[e.to].name.to_lowercase(),
            num(sx), num(sy), num(mx), num(my), num(ex), num(ey)));
        if let Some(label) = &e.label {
            s.push_str(&format!("<title>{}</title>", esc(label)));
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-size=\"12\" fill=\"#333333\">{}</text>",
                num(mx), num(my + 12.0), esc(&shorten(label, 40))));
        }
        s.push_str("</g>");
    }
    if let Some(t) = &model.title {
        s.push_str(&format!(
            "<title>{}</title><text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-size=\"18\" font-weight=\"bold\" fill=\"#222222\">{}</text>",
            esc(t), num(cx), esc(&shorten(t, MAX_LABEL_CHARS))));
    }
    s.push_str("</svg>");
    Diagram {
        svg: s,
        width,
        height,
    }
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape(&mut out, text);
    out
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    Ok(draw(&parse(source)?))
}
