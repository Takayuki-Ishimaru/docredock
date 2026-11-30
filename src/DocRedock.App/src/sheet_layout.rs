// Bounded native renderer turning an XLSX worksheet part (plus optional styles
// and sharedStrings parts) into an inert HTML fragment preserving source layout.
use crate::{
    model::BoxError,
    office::sheet_blank_styles::{numeric_display_code, SheetMasks},
    sheet_drawing::SheetDrawing,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::{HashMap, HashSet};

#[path = "sheet_conditional.rs"]
mod conditional;
#[path = "sheet_number_formats.rs"]
pub(crate) mod number_formats;
#[path = "sheet_numeric_sections.rs"]
pub(crate) mod numeric_sections;

const MAX_SHEET_BYTES: usize = 8 * 1024 * 1024;
const MAX_AUX_BYTES: usize = 4 * 1024 * 1024;
const MAX_MATRIX: u64 = 200_000;
const MAX_CELL_TEXT: usize = 8 * 1024 * 1024;
const MAX_RENDERED_BYTES: usize = 48 * 1024 * 1024;
const MAX_COLS: u32 = 16_384;
const MAX_ROWS: u32 = 1_048_576;
const DEFAULT_COL_WIDTH: f64 = 8.43;
const DEFAULT_ROW_HEIGHT: f64 = 15.0;

fn err<T>(m: &str) -> Result<T, BoxError> {
    Err(m.to_string().into())
}

fn yes(v: Option<&str>) -> bool {
    matches!(v.map(str::trim), Some("1" | "true"))
}

fn parse_doc<'x>(
    xml: &'x str,
    max: usize,
    what: &str,
) -> Result<roxmltree::Document<'x>, BoxError> {
    if xml.len() > max {
        return err(&format!("{what} exceeds size limit"));
    }
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 750_000,
        ..roxmltree::ParsingOptions::default()
    };
    Ok(roxmltree::Document::parse_with_options(xml, opts)?)
}

fn in_ns(n: &roxmltree::Node) -> bool {
    matches!(
        n.tag_name().namespace(),
        Some(
            "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
                | "http://purl.oclc.org/ooxml/spreadsheetml/main"
        )
    )
}

fn child<'a, 'b>(n: &roxmltree::Node<'a, 'b>, name: &str) -> Option<roxmltree::Node<'a, 'b>> {
    n.children()
        .find(|c| c.is_element() && c.has_tag_name(name) && in_ns(c))
}

fn num(v: Option<&str>) -> Option<f64> {
    v.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|f| f.is_finite())
}

fn own_text(n: &roxmltree::Node) -> String {
    n.children()
        .filter(|c| c.is_text())
        .map(|c| c.text().unwrap_or(""))
        .collect()
}

fn collect_text(n: &roxmltree::Node) -> String {
    let mut out = String::new();
    for c in n.children().filter(|c| c.is_element() && in_ns(c)) {
        let text = match c.tag_name().name() {
            "t" => Some(c),
            "r" => child(&c, "t"),
            _ => None,
        };
        if let Some(text) = text {
            out.push_str(&own_text(&text));
        }
    }
    out
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

fn col0(r: &str) -> Result<u32, BoxError> {
    if r.is_empty() || r.len() > 3 || !r.bytes().all(|b| b.is_ascii_alphabetic()) {
        return err("malformed cell coordinate");
    }
    let mut c: u32 = 0;
    for b in r.bytes() {
        c = c * 26 + u32::from(b.to_ascii_lowercase() - b'a' + 1);
    }
    let c0 = c
        .checked_sub(1)
        .filter(|v| *v < MAX_COLS)
        .ok_or("column out of range")?;
    Ok(c0)
}

/// Resolve an optional 1-based `@r` to a 0-based index. An omitted reference means the
/// next contiguous index; an explicit one may not repeat, go backwards or reach `max`.
pub(crate) fn resolve_index(raw: Option<&str>, next: u32, max: u32) -> Option<u32> {
    let value = match raw {
        Some(text) => text.parse::<u32>().ok()?.checked_sub(1)?,
        None => next,
    };
    (value >= next && value < max).then_some(value)
}

fn ref_parts(r: &str) -> Result<(u32, u32), BoxError> {
    let at = r
        .find(|c: char| c.is_ascii_digit())
        .ok_or("malformed cell coordinate")?;
    let (col, row) = r.split_at(at);
    if col.is_empty() || col.len() > 3 || !col.bytes().all(|b| b.is_ascii_alphabetic()) {
        return err("malformed cell coordinate");
    }
    if row.is_empty()
        || row.len() > 7
        || !row.bytes().all(|b| b.is_ascii_digit())
        || row.starts_with('0')
    {
        return err("malformed cell coordinate");
    }
    let row1: u32 = row.parse().map_err(|_| "malformed cell coordinate")?;
    if row1 == 0 || row1 > MAX_ROWS {
        return err("row out of range");
    }
    Ok((col0(col)?, row1 - 1))
}

fn range_parts(r: &str) -> Result<(u32, u32, u32, u32), BoxError> {
    let (a, b) = r.split_once(':').ok_or("malformed range")?;
    let (c1, r1) = ref_parts(a)?;
    let (c2, r2) = ref_parts(b)?;
    if c1 > c2 || r1 > r2 {
        return err("reversed range");
    }
    Ok((c1, r1, c2, r2))
}

pub(crate) fn px_width(w: f64) -> u32 {
    (w * 7.0 + 5.0 + 0.5).max(1.0) as u32
}

pub(crate) fn px_height(h: f64) -> u32 {
    (h * 4.0 / 3.0 + 0.5).max(1.0) as u32
}

fn rgb_of(n: &roxmltree::Node) -> Option<String> {
    let v = n.attribute("rgb")?;
    let hex = v.strip_prefix("FF").unwrap_or(v);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_uppercase())
    } else {
        None
    }
}

fn builtin_code(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        12 => "# ?/?",
        13 => "# ??/??",
        37 => "#,##0 ;(#,##0)",
        38 => "#,##0 ;[Red](#,##0)",
        39 => "#,##0.00;(#,##0.00)",
        40 => "#,##0.00;[Red](#,##0.00)",
        _ => return None,
    })
}

struct SimpleNum {
    dec: Option<usize>,
    group: bool,
    percent: bool,
}

// Accept only simple numeric codes; anything with sections, dates, text
// placeholders or conditions is declined so hidden formatting can't mislead.
fn parse_simple(code: &str) -> Option<SimpleNum> {
    if code == "General" {
        return Some(SimpleNum {
            dec: None,
            group: false,
            percent: false,
        });
    }
    if code.contains([
        ';', '"', '\\', '_', '@', '[', ']', '*', '$', '(', ')', '/', 'e', 'E', '?', '+', '-',
    ]) {
        return None;
    }
    let mut it = code.chars().peekable();
    let mut int = String::new();
    while let Some(&c) = it.peek() {
        if matches!(c, '#' | '0' | ',') {
            int.push(c);
            it.next();
        } else {
            break;
        }
    }
    if int.is_empty() || int.chars().filter(|&c| c == '0').count() != 1 {
        return None;
    }
    let group = int.contains(',');
    if int.chars().next() != Some(if group { '#' } else { '0' }) || (group && !int.ends_with('0')) {
        return None;
    }
    let mut dec = 0usize;
    if it.peek() == Some(&'.') {
        it.next();
        while it.peek() == Some(&'0') {
            it.next();
            dec += 1;
            if dec > 12 {
                return None;
            }
        }
    }
    let mut percent = false;
    if it.peek() == Some(&'%') {
        it.next();
        percent = true;
    }
    if it.next().is_some() {
        return None;
    }
    Some(SimpleNum {
        dec: Some(dec),
        group,
        percent,
    })
}

fn group_digits(int: &str) -> String {
    let rev: Vec<char> = int.chars().rev().collect();
    let mut o = String::new();
    for (i, c) in rev.iter().enumerate() {
        if i > 0 && i % 3 == 0 {
            o.push(',');
        }
        o.push(*c);
    }
    o.chars().rev().collect()
}

fn format_number(raw: &str, f: &SimpleNum) -> String {
    let Ok(v) = raw.trim().parse::<f64>() else {
        return raw.to_string();
    };
    if !v.is_finite() {
        return raw.to_string();
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let x = if f.percent {
        (v * 100.0).abs()
    } else {
        v.abs()
    };
    if !x.is_finite() {
        return raw.to_owned();
    }
    let body = match f.dec {
        None => format!("{x}"),
        Some(d) => format!("{:.*}", d, x),
    };
    let (ip, frac) = match body.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (body, None),
    };
    let ip = if f.group { group_digits(&ip) } else { ip };
    let suffix = if f.percent { "%" } else { "" };
    match frac {
        Some(b) => format!("{sign}{ip}.{b}{suffix}"),
        None => format!("{sign}{ip}{suffix}"),
    }
}

#[derive(Default)]
struct CellFmt {
    num: Option<CellNumber>,
    bold: bool,
    italic: bool,
    color: Option<String>,
    fill: Option<String>,
    unresolved_color: bool,
    unresolved_fill: bool,
    ha: Option<&'static str>,
    va: Option<&'static str>,
    wrap: bool,
    indent: Option<u32>,
}

enum CellNumber {
    Basic(SimpleNum),
    Parenthesized(SimpleNum, bool),
    Sectioned(numeric_sections::NumericFormat),
    Advanced(number_formats::NumberFormat),
}

impl CellNumber {
    fn parse(id: u32, custom_code: Option<&str>) -> Option<Self> {
        let code = custom_code.or_else(|| builtin_code(id));
        code.and_then(parse_simple)
            .map(Self::Basic)
            .or_else(|| code.and_then(Self::parse_parenthesized))
            .or_else(|| code.and_then(numeric_sections::parse).map(Self::Sectioned))
            .or_else(|| number_formats::parse(id, custom_code).map(Self::Advanced))
    }

    fn parse_parenthesized(code: &str) -> Option<Self> {
        let (positive, negative) = code.split_once(';')?;
        let positive = positive.trim_end();
        let (negative, red) = negative
            .strip_prefix("[Red]")
            .map_or((negative, false), |code| (code, true));
        let absolute = negative.strip_prefix('(')?.strip_suffix(')')?;
        if absolute != positive || positive == "General" {
            return None;
        }
        Some(Self::Parenthesized(parse_simple(positive)?, red))
    }
}

pub(crate) fn supports_visible_custom_format(id: u32, code: &str) -> bool {
    CellNumber::parse(id, Some(code)).is_some()
}

struct Styles {
    cells: Vec<CellFmt>,
    differential: Vec<Option<conditional::Style>>,
    masks: SheetMasks,
}

fn parse_styles(xml: Option<&str>) -> Result<Styles, BoxError> {
    let mut codes: HashMap<u32, String> = HashMap::new();
    let mut fills = Vec::new();
    let mut fonts = Vec::new();
    let mut xfs: Vec<CellFmt> = Vec::new();
    let Some(xml) = xml else {
        return Ok(Styles {
            cells: vec![CellFmt::default()],
            differential: Vec::new(),
            masks: SheetMasks::default(),
        });
    };
    let doc = parse_doc(xml, MAX_AUX_BYTES, "styles part")?;
    let root = doc.root_element();
    if !root.has_tag_name("styleSheet") || !in_ns(&root) {
        return err("unexpected styles root");
    }
    conditional::reject_hidden_formatting(root)?;
    let masks = SheetMasks::read(root)?;
    if let Some(nf) = child(&root, "numFmts") {
        for n in nf.children().filter(|c| c.is_element() && in_ns(c)) {
            if !n.has_tag_name("numFmt") {
                return err("unexpected numFmts child");
            }
            let id: u32 = n
                .attribute("numFmtId")
                .and_then(|s| s.parse().ok())
                .ok_or("bad numFmtId")?;
            let code = n
                .attribute("formatCode")
                .ok_or("missing custom number format code")?;
            let numeric = numeric_display_code(code).unwrap_or_else(|| code.to_owned());
            if codes.insert(id, numeric).is_some() {
                return err("duplicate custom number format ID");
            }
        }
    }
    if let Some(fl) = child(&root, "fills") {
        for n in fl.children().filter(|c| c.is_element() && in_ns(c)) {
            let mut rgb = None;
            let mut unresolved = false;
            if let Some(pf) = child(&n, "patternFill") {
                let t = pf.attribute("patternType").unwrap_or("solid");
                if t == "solid" {
                    if let Some(fg) = child(&pf, "fgColor") {
                        rgb = rgb_of(&fg);
                        unresolved = rgb.is_none();
                    }
                } else if t != "none" {
                    unresolved = true;
                }
            } else if child(&n, "gradientFill").is_some() {
                unresolved = true;
            }
            fills.push((rgb, unresolved));
        }
    }
    if let Some(fo) = child(&root, "fonts") {
        for n in fo.children().filter(|c| c.is_element() && in_ns(c)) {
            let b = yes(child(&n, "b").map(|x| x.attribute("val").unwrap_or("1")));
            let i = yes(child(&n, "i").map(|x| x.attribute("val").unwrap_or("1")));
            let color = child(&n, "color");
            let rgb = color.and_then(|color| rgb_of(&color));
            let unresolved =
                rgb.is_none() && color.is_some_and(|color| !yes(color.attribute("auto")));
            fonts.push((b, i, rgb, unresolved));
        }
    }
    let Some(cx) = child(&root, "cellXfs") else {
        return err("missing cellXfs");
    };
    for n in cx.children().filter(|c| c.is_element() && in_ns(c)) {
        if !n.has_tag_name("xf") {
            return err("unexpected cellXfs child");
        }
        let mut f = CellFmt::default();
        let id = match masks.number_format(xfs.len()) {
            Some(id) => id,
            None => n
                .attribute("numFmtId")
                .map(str::parse::<u32>)
                .transpose()?
                .unwrap_or(0),
        };
        let custom_code = codes.get(&id).map(String::as_str);
        f.num = Some(
            CellNumber::parse(id, custom_code)
                .ok_or_else(|| format!("unsupported number format {id}"))?,
        );
        let fill_id = n
            .attribute("fillId")
            .map(str::parse::<usize>)
            .transpose()?
            .unwrap_or(0);
        if let Some((rgb, unresolved)) = fills.get(fill_id) {
            f.fill = rgb.clone();
            f.unresolved_fill = *unresolved;
        }
        let font_id = n
            .attribute("fontId")
            .map(str::parse::<usize>)
            .transpose()?
            .unwrap_or(0);
        if let Some((b, i, c, unresolved)) = fonts.get(font_id) {
            f.bold = *b;
            f.italic = *i;
            f.color = c.clone();
            f.unresolved_color = *unresolved;
        }
        if let Some(al) = child(&n, "alignment") {
            f.ha = match al.attribute("horizontal") {
                Some("left") => Some("left"),
                Some("center") => Some("center"),
                Some("right") => Some("right"),
                Some(v) if v.trim().is_empty() => None,
                Some(_) => return err("unsupported horizontal alignment"),
                None => None,
            };
            f.va = match al.attribute("vertical") {
                Some("top") => Some("top"),
                Some("center") => Some("center"),
                Some("bottom") => Some("bottom"),
                Some(v) if v.trim().is_empty() => None,
                Some(_) => return err("unsupported vertical alignment"),
                None => None,
            };
            f.wrap = yes(al.attribute("wrapText"));
            f.indent = al
                .attribute("indent")
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|v| *v > 0 && *v <= 20);
        }
        xfs.push(f);
    }
    if xfs.is_empty() {
        xfs.push(CellFmt::default());
    }
    Ok(Styles {
        cells: xfs,
        differential: conditional::styles(root),
        masks,
    })
}

fn parse_sst(xml: Option<&str>) -> Result<Vec<String>, BoxError> {
    let Some(xml) = xml else {
        return Ok(Vec::new());
    };
    let doc = parse_doc(xml, MAX_AUX_BYTES, "sharedStrings part")?;
    let root = doc.root_element();
    if !root.has_tag_name("sst") || !in_ns(&root) {
        return err("unexpected sharedStrings root");
    }
    let mut out = Vec::new();
    for n in root.children().filter(|c| c.is_element() && in_ns(c)) {
        if !n.has_tag_name("si") {
            return err("unexpected sst child");
        }
        out.push(collect_text(&n));
    }
    Ok(out)
}

#[derive(Default)]
enum Value {
    #[default]
    Empty,
    Text(String),
    Num(String),
}

struct Cell {
    style: u32,
    value: Value,
    masked: bool,
}

struct ColDim {
    width: Option<f64>,
    hidden: bool,
}

struct RowDim {
    height: Option<f64>,
    hidden: bool,
}

#[derive(Default)]
pub(crate) struct SheetDisplay<'a> {
    pub(crate) date_1904: bool,
    pub(crate) drawing: Option<&'a SheetDrawing>,
}

pub(crate) fn render_sheet_layout(
    sheet_xml: &str,
    styles_xml: Option<&str>,
    shared_strings_xml: Option<&str>,
    sheet_name: &str,
    display: SheetDisplay<'_>,
) -> Result<String, BoxError> {
    render_sheet_layout_in_area(
        sheet_xml,
        styles_xml,
        shared_strings_xml,
        sheet_name,
        display,
        None,
    )
}

/// Source row and column bounds are zero-based and inclusive.
#[derive(Clone, Copy)]
pub(crate) struct SheetArea {
    pub first_row: u32,
    pub last_row: u32,
    pub first_column: u32,
    pub last_column: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct PrintArea {
    pub cells: SheetArea,
    pub drawing_origin: (u64, u64),
}

pub(crate) fn render_sheet_layout_in_area(
    sheet_xml: &str,
    styles_xml: Option<&str>,
    shared_strings_xml: Option<&str>,
    sheet_name: &str,
    display: SheetDisplay<'_>,
    print: Option<PrintArea>,
) -> Result<String, BoxError> {
    let doc = parse_doc(sheet_xml, MAX_SHEET_BYTES, "sheet part")?;
    let root = doc.root_element();
    if !root.has_tag_name("worksheet") || !in_ns(&root) {
        return err("unexpected worksheet root");
    }
    if root.descendants().any(|node| {
        node.is_element()
            && matches!(node.tag_name().name(), "dataBar" | "iconSet")
            && matches!(node.attribute("showValue"), Some("0" | "false"))
    }) {
        return err("conditional formats that hide cell values are unsupported");
    }
    let styles = parse_styles(styles_xml)?;
    styles.masks.check_worksheet(root)?;
    let xfs = &styles.cells;
    let conditional = conditional::Rules::parse(root, &styles.differential)?;
    let sst = parse_sst(shared_strings_xml)?;
    let views = child(&root, "sheetViews");
    let view_has_disabled = |attribute| {
        views.is_some_and(|views| {
            views
                .children()
                .filter(|node| in_ns(node) && node.has_tag_name("sheetView"))
                .any(|node| matches!(node.attribute(attribute), Some("0" | "false")))
        })
    };
    let hide_zeros = view_has_disabled("showZeros");
    let hide_gridlines = view_has_disabled("showGridLines");

    let mut def_col = DEFAULT_COL_WIDTH;
    let mut def_row = DEFAULT_ROW_HEIGHT;
    let mut default_row_hidden = false;
    if let Some(fp) = child(&root, "sheetFormatPr") {
        default_row_hidden = yes(fp.attribute("zeroHeight"));
        if let Some(w) = num(fp.attribute("defaultColWidth"))
            .or_else(|| num(fp.attribute("baseColWidth")).map(|b| b + 0.71))
        {
            if w > 0.0 && w < 1_000_000.0 {
                def_col = w;
            }
        }
        if let Some(h) = num(fp.attribute("defaultRowHeight")) {
            if h > 0.0 && h < 1_000_000.0 {
                def_row = h;
            }
        }
    }

    let mut col_dims: HashMap<u32, ColDim> = HashMap::new();
    if let Some(cols) = child(&root, "cols") {
        for c in cols.children().filter(|n| n.is_element() && in_ns(n)) {
            if !c.has_tag_name("col") {
                return err("unexpected cols child");
            }
            let lo: u32 = c
                .attribute("min")
                .and_then(|s| s.parse().ok())
                .ok_or("col missing min")?;
            let hi: u32 = c
                .attribute("max")
                .and_then(|s| s.parse().ok())
                .unwrap_or(lo);
            if lo == 0 || hi < lo || hi > MAX_COLS {
                return err("malformed col range");
            }
            let w = num(c.attribute("width"));
            if let Some(v) = &w {
                if !(0.0..1_000_000.0).contains(v) {
                    return err("malformed col width");
                }
            }
            let hidden = yes(c.attribute("hidden")) || w == Some(0.0);
            for i in (lo - 1)..hi {
                if col_dims.contains_key(&i) {
                    return err("duplicate column definition");
                }
                col_dims.insert(i, ColDim { width: w, hidden });
            }
        }
    }

    let mut row_dims: HashMap<u32, RowDim> = HashMap::new();
    let mut cells: HashMap<(u32, u32), Cell> = HashMap::new();
    let mut text_budget = MAX_CELL_TEXT;
    let mut cell_count = 0u64;
    let mut max_col = 0u32;
    let mut max_row = 0u32;
    let Some(sd) = child(&root, "sheetData") else {
        return err("missing sheetData");
    };
    let mut next_row = 0u32;
    for r in sd.children().filter(|n| n.is_element() && in_ns(n)) {
        if !r.has_tag_name("row") {
            return err("unexpected sheetData child");
        }
        let r1 = resolve_index(r.attribute("r"), next_row, MAX_ROWS)
            .ok_or("row references are out of order or beyond the cap")?;
        next_row = r1 + 1;
        let h = num(r.attribute("ht"));
        if let Some(v) = &h {
            if !(0.0..1_000_000.0).contains(v) {
                return err("malformed row height");
            }
        }
        let hidden = yes(r.attribute("hidden")) || h == Some(0.0);
        row_dims.insert(r1, RowDim { height: h, hidden });
        max_row = max_row.max(r1);
        let mut next_col = 0u32;
        for c in r.children().filter(|n| n.is_element() && in_ns(n)) {
            if !c.has_tag_name("c") {
                return err("unexpected row child");
            }
            let ci = match c.attribute("r") {
                Some(cref) => {
                    let (ci, ri) = ref_parts(cref)?;
                    if ri != r1 {
                        return err("cell reference does not match row");
                    }
                    ci
                }
                None => next_col,
            };
            if !(next_col..MAX_COLS).contains(&ci) {
                return err("cell references are out of order or beyond the cap");
            }
            next_col = ci + 1;
            let key = (r1, ci);
            cell_count += 1;
            if cell_count > MAX_MATRIX {
                return err("sheet exceeds cell limit");
            }
            if !hidden && !col_dims.get(&ci).is_some_and(|dim| dim.hidden) {
                cells.insert(key, read_cell(&c, &sst, &styles, &mut text_budget)?);
            }
            max_col = max_col.max(ci);
        }
    }

    let mut covered: HashSet<(u32, u32)> = HashSet::new();
    let mut anchors: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    if let Some(mc) = child(&root, "mergeCells") {
        for m in mc.children().filter(|n| n.is_element() && in_ns(n)) {
            if !m.has_tag_name("mergeCell") {
                return err("unexpected mergeCells child");
            }
            let (c1, r1, c2, r2) = range_parts(m.attribute("ref").ok_or("mergeCell missing ref")?)?;
            let cells_to_check = if default_row_hidden {
                // The merge still expands its original coordinates, including hidden gaps.
                let cells_in_merge = u64::from(r2 - r1 + 1) * u64::from(c2 - c1 + 1);
                cells_in_merge + (covered.len() + anchors.len()) as u64
            } else {
                u64::from(r2.max(max_row) + 1) * u64::from(c2.max(max_col) + 1)
            };
            if cells_to_check > MAX_MATRIX {
                return err("sheet matrix exceeds size limit");
            }
            for ri in r1..=r2 {
                for ci in c1..=c2 {
                    if ri > MAX_ROWS - 1 || ci > MAX_COLS - 1 {
                        return err("merge out of range");
                    }
                    let k = (ri, ci);
                    if ri == r1 && ci == c1 {
                        if covered.contains(&k) {
                            return err("overlapping merges");
                        }
                        continue;
                    }
                    if anchors.contains_key(&k) || !covered.insert(k) {
                        return err("overlapping merges");
                    }
                }
            }
            if anchors
                .insert((r1, c1), (r2 - r1 + 1, c2 - c1 + 1))
                .is_some()
            {
                return err("overlapping merges");
            }
            max_col = max_col.max(c2);
            max_row = max_row.max(r2);
        }
    }
    for i in col_dims.keys() {
        max_col = max_col.max(*i);
    }
    for i in row_dims.keys() {
        max_row = max_row.max(*i);
    }
    let area = print.map(|area| area.cells).unwrap_or(SheetArea {
        first_row: 0,
        last_row: max_row,
        first_column: 0,
        last_column: max_col,
    });
    if area.first_row > area.last_row
        || area.first_column > area.last_column
        || area.last_row >= MAX_ROWS
        || area.last_column >= MAX_COLS
    {
        return err("invalid worksheet print area");
    }
    let in_row = |row| (area.first_row..=area.last_row).contains(&row);
    let in_col = |column| (area.first_column..=area.last_column).contains(&column);
    let (recorded_rows, regular_rows) = if default_row_hidden {
        let mut kept: Vec<_> = row_dims
            .iter()
            .filter(|(row, dim)| in_row(**row) && !dim.hidden)
            .map(|(&row, _)| row)
            .collect();
        kept.sort_unstable();
        (kept, 0..0)
    } else {
        (Vec::new(), area.first_row..area.last_row + 1)
    };
    let vis_cols: Vec<u32> = (area.first_column..=area.last_column)
        .filter(|i| !col_dims.get(i).is_some_and(|d| d.hidden))
        .collect();
    let (rows, cols) = if default_row_hidden {
        (recorded_rows.len() as u64, vis_cols.len().max(1) as u64)
    } else {
        (
            u64::from(area.last_row - area.first_row) + 1,
            u64::from(area.last_column - area.first_column) + 1,
        )
    };
    if rows
        .checked_mul(cols)
        .filter(|m| *m <= MAX_MATRIX)
        .is_none()
    {
        return err("sheet matrix exceeds size limit");
    }

    let row_hidden = |row: u32| match row_dims.get(&row) {
        Some(dim) => dim.hidden,
        None => default_row_hidden,
    };
    let mut visible_anchors = HashMap::new();
    for (&(row, col), &(rows, columns)) in &anchors {
        let visible_rows = (row..row + rows).filter(|r| in_row(*r) && !row_hidden(*r));
        let visible_cols = (col..col + columns)
            .filter(|c| in_col(*c) && !col_dims.get(c).is_some_and(|dim| dim.hidden));
        if let (Some(top), Some(left)) = (visible_rows.clone().next(), visible_cols.clone().next())
        {
            visible_anchors.insert(
                (top, left),
                (
                    visible_rows.count(),
                    visible_cols.count(),
                    (top == row && left == col).then_some((row, col)),
                ),
            );
        }
    }
    let widths = vis_cols
        .iter()
        .map(|column| {
            px_width(
                col_dims
                    .get(column)
                    .and_then(|dim| dim.width)
                    .unwrap_or(def_col),
            )
        })
        .collect::<Vec<_>>();
    let total_width: u64 = widths.iter().map(|&width| u64::from(width)).sum();
    let drawing = display.drawing.filter(|drawing| !drawing.svg.is_empty());
    let name = esc(sheet_name);
    conditional.check_budget(cells.len())?;
    let mut out = String::new();
    let layout = if let Some(drawing) = drawing {
        let style = match print {
            Some(_) => format!("position:relative;width:{total_width}px;overflow:hidden"),
            None => {
                let width = total_width.max(u64::from(drawing.width_px));
                format!(
                    "position:relative;width:{width}px;min-height:{}px",
                    drawing.height_px
                )
            }
        };
        out.push_str(&format!(
            "<section class=\"sheet-with-drawing\"><div>{name}</div>\
             <div style=\"{style}\">"
        ));
        "border-collapse:separate;border-spacing:0"
    } else {
        "border-collapse:collapse"
    };
    out.push_str(&format!("<table class=\"sheet-layout\" style=\"{layout};table-layout:fixed;font-family:sans-serif;width:{total_width}px\""));
    if drawing.is_some() {
        out.push_str(&format!(" aria-label=\"{name}\">"));
    } else {
        out.push_str(&format!("><caption>{name}</caption>"));
    }
    out.push_str("<colgroup>");
    for width in widths {
        out.push_str(&format!("<col style=\"width:{width}px\">"));
    }
    out.push_str("</colgroup><tbody>");
    for ri in recorded_rows
        .into_iter()
        .chain(regular_rows)
        .filter(|&ri| !row_hidden(ri))
    {
        let rd = row_dims.get(&ri);
        let h = rd.and_then(|d| d.height).unwrap_or(def_row);
        out.push_str(&format!("<tr style=\"height:{}px\">", px_height(h)));
        for ci in &vis_cols {
            let k = (ri, *ci);
            let merge = visible_anchors.get(&k);
            if merge.is_none() && covered.contains(&k) {
                continue;
            }
            let (rs, cs, source_key) = merge.copied().unwrap_or((1, 1, Some(k)));
            let cell = source_key.and_then(|key| cells.get(&key));
            let style = cell
                .map(|c| c.style)
                .and_then(|s| xfs.get(s as usize))
                .unwrap_or(&xfs[0]);
            let border = if hide_gridlines {
                "0"
            } else {
                "1px solid #999"
            };
            let numeric = cell.is_some_and(|cell| matches!(cell.value, Value::Num(_)));
            let conditional = match (source_key, cell.map(|cell| &cell.value)) {
                (Some((row, col)), Some(Value::Num(value))) => conditional.select(row, col, value),
                _ => conditional::Selection::default(),
            };
            let horizontal = style.ha.unwrap_or(if numeric { "right" } else { "left" });
            let mut css = if drawing.is_some() {
                format!(
                    "border:0;padding:0;position:relative;overflow:hidden;text-align:{horizontal}"
                )
            } else {
                format!("border:{border};padding:1px 3px;overflow:hidden;vertical-align:bottom;text-align:{horizontal}")
            };
            if drawing.is_some() && !hide_gridlines {
                css.push_str(";box-shadow:inset -1px -1px #999");
            }
            if let Some(v) = style.va {
                css = css.replace("vertical-align:bottom", &format!("vertical-align:{v}"));
            }
            if style.wrap {
                css.push_str(";white-space:normal;word-wrap:break-word");
            } else {
                css.push_str(";white-space:nowrap");
            }
            if let Some(n) = style.indent.filter(|_| drawing.is_none()) {
                css.push_str(&format!(";padding-left:{}px", 12 * n));
            }
            if conditional.bold.unwrap_or(style.bold) {
                css.push_str(";font-weight:bold");
            }
            if conditional.italic.unwrap_or(style.italic) {
                css.push_str(";font-style:italic");
            }
            let mut span = String::new();
            if rs > 1 {
                span.push_str(&format!(" rowspan=\"{rs}\""));
            }
            if cs > 1 {
                span.push_str(&format!(" colspan=\"{cs}\""));
            }
            let mut number_color = None;
            let mut text = match cell.map(|c| &c.value) {
                Some(_) if cell.is_some_and(|cell| cell.masked) => String::new(),
                Some(Value::Text(t)) => esc(t),
                Some(Value::Num(value))
                    if hide_zeros && value.parse::<f64>().is_ok_and(|number| number == 0.0) =>
                {
                    String::new()
                }
                Some(Value::Num(nv)) => match &style.num {
                    Some(CellNumber::Basic(f)) => esc(&format_number(nv, f)),
                    Some(CellNumber::Parenthesized(format, red)) => {
                        let number = format_number(nv, format);
                        if let Some(absolute) = number.strip_prefix('-') {
                            if *red {
                                number_color = Some("FF0000");
                            }
                            format!("({})", esc(absolute))
                        } else {
                            esc(&number)
                        }
                    }
                    Some(CellNumber::Sectioned(format)) => {
                        if let Some((text, color)) = format.render(nv) {
                            number_color = color;
                            esc(&text)
                        } else {
                            "########".into()
                        }
                    }
                    Some(CellNumber::Advanced(f)) => esc(&f
                        .render(nv, display.date_1904)
                        .unwrap_or_else(|| "########".into())),
                    None => esc(nv),
                },
                _ => String::new(),
            };
            let foreground = number_color.or(style.color.as_deref());
            let background = style.fill.as_deref();
            if (conditional.foreground.is_some() || conditional.background.is_some())
                && ((conditional.foreground.or(foreground).is_none() && style.unresolved_color)
                    || (conditional.background.or(background).is_none() && style.unresolved_fill))
            {
                return err("conditional format interacts with an unresolved base color");
            }
            if conditional.hides_value(foreground, background) {
                text.clear();
            }
            if let Some(color) = conditional.foreground.or(foreground) {
                css.push_str(&format!(";color:#{color}"));
            }
            if let Some(color) = conditional.background.or(background) {
                css.push_str(&format!(";background-color:#{color}"));
            }
            if drawing.is_some() && !text.is_empty() {
                let align = match style.va {
                    Some("middle") => "center",
                    Some("top") => "flex-start",
                    _ => "flex-end",
                };
                let indent = style.indent.map_or(3, |n| 12 * n);
                out.push_str(&format!("<td{span} style=\"{css}\"><div style=\"position:absolute;inset:0;overflow:hidden;display:flex;align-items:{align};padding:0 3px 0 {indent}px\"><span style=\"display:block;width:100%;overflow:hidden\">{text}</span></div></td>"));
            } else {
                out.push_str(&format!("<td{span} style=\"{css}\">{text}</td>"));
            }
            if out.len() > MAX_RENDERED_BYTES {
                return err("sheet HTML exceeds the output limit");
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    if let Some(drawing) = drawing {
        if drawing.svg.len().div_ceil(3) * 4 > MAX_RENDERED_BYTES.saturating_sub(out.len()) {
            return err("sheet drawing exceeds the output limit");
        }
        let placement = match print {
            Some(print) => format!(
                "left:-{}px;top:-{}px",
                print.drawing_origin.0, print.drawing_origin.1
            ),
            None => "left:0;top:0".into(),
        };
        out.push_str(&format!(
            "<img alt=\"Worksheet drawing\" style=\"position:absolute;{placement};max-width:none;pointer-events:none\" width=\"{}\" height=\"{}\" src=\"data:image/svg+xml;base64,",
            drawing.width_px, drawing.height_px
        ));
        STANDARD.encode_string(&drawing.svg, &mut out);
        out.push_str("\"></div></section>");
    }
    if let Some(drawing) = display.drawing {
        for notice in &drawing.warnings {
            out.push_str(&format!(
                "<p class=\"sheet-drawing-note\">{}</p>",
                esc(notice)
            ));
        }
    }
    if out.len() > MAX_RENDERED_BYTES {
        return err("sheet HTML exceeds the output limit");
    }
    Ok(out)
}

fn read_cell(
    c: &roxmltree::Node,
    sst: &[String],
    styles: &Styles,
    budget: &mut usize,
) -> Result<Cell, BoxError> {
    let style = c
        .attribute("s")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if style as usize >= styles.cells.len() {
        return err("cell references unknown style");
    }
    let replacement = styles.masks.replacement(c)?;
    let ty = c.attribute("t").unwrap_or("n");
    if let Some(text) = replacement.filter(|_| ty != "n") {
        *budget = budget
            .checked_sub(text.len())
            .ok_or("worksheet cell text exceeds the output limit")?;
        return Ok(Cell {
            style,
            value: Value::Text(text.to_owned()),
            masked: false,
        });
    }
    let v = child(c, "v").map(|n| own_text(&n));
    let value = match ty {
        "s" => {
            let i: usize = v
                .as_deref()
                .ok_or("shared string cell missing v")?
                .trim()
                .parse()
                .map_err(|_| "bad shared string index")?;
            let text = sst.get(i).ok_or("shared string index out of range")?;
            if text.len() > *budget {
                return err("worksheet cell text exceeds the output limit");
            }
            Value::Text(text.clone())
        }
        "inlineStr" => Value::Text(child(c, "is").map(|n| collect_text(&n)).unwrap_or_default()),
        "str" | "e" => Value::Text(v.unwrap_or_default()),
        "b" => Value::Text(match v.as_deref().map(|s| s.trim()) {
            Some("1") | Some("true") => "TRUE".into(),
            Some("0") | Some("false") => "FALSE".into(),
            _ => return err("malformed boolean cell"),
        }),
        "n" => match v {
            Some(t) if !t.trim().is_empty() => Value::Num(t.trim().to_string()),
            _ => Value::Empty, // formula with no cached value: render empty, never evaluate
        },
        _ => return err("unknown cell type"),
    };
    let size = match &value {
        Value::Text(text) | Value::Num(text) => text.len(),
        Value::Empty => 0,
    };
    *budget = budget
        .checked_sub(size)
        .ok_or("worksheet cell text exceeds the output limit")?;
    Ok(Cell {
        style,
        value,
        masked: replacement.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    fn sheet(inner: &str) -> String {
        format!("<worksheet xmlns=\"{NS}\">{inner}</worksheet>")
    }
    fn render(s: &str) -> Result<String, BoxError> {
        render_sheet_layout(s, None, None, "S", SheetDisplay::default())
    }

    #[test]
    fn implicit_sheet_coordinates_mixed_omissions_and_bounds() {
        // The omitted references resolve to A1, D3 and row 4, respectively.
        let mixed = sheet(
            "<sheetData>\
             <row><c><v>11</v></c><c r=\"B1\"><v>12</v></c></row>\
             <row r=\"3\"><c r=\"C3\"><v>33</v></c><c><v>34</v></c></row>\
             <row><c r=\"A4\"><v>41</v></c></row>\
             </sheetData>",
        );
        let h = render(&mixed).unwrap();
        let rows: Vec<_> = h.split("<tr ").skip(1).collect();
        assert_eq!(rows.len(), 4, "{h}");
        let values = |row_index: usize| {
            rows[row_index]
                .split("<td")
                .skip(1)
                .map(|cell| {
                    cell.split_once('>')
                        .unwrap()
                        .1
                        .split_once("</td>")
                        .unwrap()
                        .0
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(values(0), ["11", "12", "", ""]);
        assert_eq!(values(1), ["", "", "", ""]);
        assert_eq!(values(2), ["", "", "33", "34"]);
        assert_eq!(values(3), ["41", "", "", ""]);
        // A hidden implicit row keeps its resolved index and drops its cells.
        let hidden = sheet(
            "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\"1\"/>\
             <sheetData><row ht=\"12\" hidden=\"true\" customHeight=\"1\"><c t=\"inlineStr\"><is><t>gone</t></is></c></row>\
             <row r=\"3\" ht=\"30\" customHeight=\"1\"><c t=\"inlineStr\"><is><t>seen</t></is></c></row></sheetData>",
        );
        let h = render(&hidden).unwrap();
        assert!(!h.contains("gone") && h.contains("seen"), "{h}");
        assert!(h.contains("<tr style=\"height:40px\">"), "{h}");
        assert_eq!(h.matches("<tr").count(), 1);
        // Explicit references stay ordered, in range and consistent with their parent row.
        for bad in [
            "<sheetData><row r=\"2\"><c><v>x</v></c></row><row r=\"2\"><c><v>y</v></c></row></sheetData>",
            "<sheetData><row><c><v>x</v></c></row><row r=\"1\"><c><v>y</v></c></row></sheetData>",
            "<sheetData><row><c r=\"B1\"><v>x</v></c><c r=\"A1\"><v>y</v></c></row></sheetData>",
            "<sheetData><row><c r=\"XFD1\"/><c/></row></sheetData>",
            "<sheetData><row><c r=\"A2\"><v>x</v></c></row></sheetData>",
            "<sheetData><row r=\"1048576\"><c><v>x</v></c></row><row><c><v>y</v></c></row></sheetData>",
            "<sheetData><row r=\"0\"><c><v>x</v></c></row></sheetData>",
            "<sheetData><row r=\"2001\"><c r=\"A100\"><v>x</v></c></row></sheetData>",
        ] {
            assert!(render(&sheet(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn conditional_numeric_rules_apply_to_ranges_in_priority_order() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}"><cellXfs><xf/></cellXfs>
            <dxfs><dxf><font><b/></font><fill><patternFill><bgColor rgb="FFFFEF00"/></patternFill></fill></dxf>
            <dxf><font><color rgb="FF1177DD"/></font></dxf></dxfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData>
            <row r="1"><c r="A1"><v>9</v></c><c r="B1"><v>99</v></c><c r="C1"><v>10</v></c></row>
            <row r="2"><c r="A2"><v>11</v></c></row></sheetData>
            <conditionalFormatting sqref="A1:A2 C1">
              <cfRule type="cellIs" dxfId="0" priority="2" operator="greaterThanOrEqual"><formula>10</formula></cfRule>
              <cfRule type="cellIs" dxfId="1" priority="1" operator="equal" stopIfTrue="1"><formula>=10</formula></cfRule>
            </conditionalFormatting>"#,
        );
        let output =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        let cells: Vec<_> = output
            .split("<td")
            .skip(1)
            .map(|cell| cell.split_once("</td>").unwrap().0)
            .collect();
        assert!(!cells[0].contains("background-color") && cells[0].ends_with(">9"));
        assert!(!cells[1].contains("background-color") && cells[1].ends_with(">99"));
        assert!(cells[2].contains("color:#1177DD") && cells[2].ends_with(">10"));
        assert!(!cells[2].contains("background-color"));
        assert!(
            cells[3].contains("background-color:#FFEF00") && cells[3].contains("font-weight:bold")
        );
        assert!(cells[3].ends_with(">11"));
        let between = input.replace("greaterThanOrEqual", "between").replace(
            "<formula>10</formula>",
            "<formula>10</formula><formula>11</formula>",
        );
        let bounded =
            render_sheet_layout(&between, Some(&styles), None, "S", SheetDisplay::default())
                .unwrap();
        assert_eq!(bounded.matches("background-color:#FFEF00").count(), 1);
    }

    #[test]
    fn conditional_formats_cannot_expose_concealed_or_unsupported_values() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}"><cellXfs><xf/></cellXfs>
            <dxfs><dxf><font><color rgb="FFFFFFFF"/></font></dxf></dxfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row r="1"><c r="A1"><v>381928</v></c><c r="B1"><v>123</v></c></row></sheetData>
            <conditionalFormatting sqref="A1">
              <cfRule type="cellIs" dxfId="0" priority="1" operator="greaterThan"><formula>0</formula></cfRule>
            </conditionalFormatting>"#,
        );
        let output =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert!(!output.contains("381928") && output.contains(">123</td>"));
        let differential_num_fmt = styles.replace(
            "<font><color rgb=\"FFFFFFFF\"/></font>",
            "<numFmt numFmtId=\"164\" formatCode=\";;;\"/>",
        );
        assert!(render_sheet_layout(
            &input,
            Some(&differential_num_fmt),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
        let transparent = styles.replace("FFFFFFFF", "00112233");
        assert!(render_sheet_layout(
            &input,
            Some(&transparent),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
        let unresolved_font = styles
            .replace(
                "<cellXfs>",
                "<fonts><font><color theme=\"1\"/></font></fonts><cellXfs>",
            )
            .replace(
                "<font><color rgb=\"FFFFFFFF\"/></font>",
                "<fill><patternFill><bgColor rgb=\"FF000000\"/></patternFill></fill>",
            );
        assert!(render_sheet_layout(
            &input,
            Some(&unresolved_font),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
        let expression = input.replace("<formula>0</formula>", "<formula>B1</formula>");
        assert!(render_sheet_layout(
            &expression,
            Some(&styles),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
        let extension = input.replace("</worksheet>", r#"<extLst><ext><dxf><font><color rgb="FFFFFFFF"/></font></dxf></ext></extLst></worksheet>"#);
        assert!(render_sheet_layout(
            &extension,
            Some(&styles),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
    }

    #[test]
    fn default_hidden_rows_source_html_preserves_explicit_visible_rows() {
        let hidden = sheet(
            "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\" 1 \"/>\
<sheetData>\
<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>keep1</t></is></c></row>\
<row r=\"2\" hidden=\"0\"><c r=\"A2\" t=\"inlineStr\"><is><t>keep2</t></is></c></row>\
<row r=\"3\" hidden=\" true \"><c r=\"A3\" t=\"inlineStr\"><is><t>drop3</t></is></c></row>\
<row r=\"9\" ht=\"0\" customHeight=\"1\"><c r=\"A9\" t=\"inlineStr\"><is><t>drop9</t></is></c></row>\
</sheetData>",
        );
        let h = render(&hidden).unwrap();
        assert!(h.contains("keep1") && h.contains("keep2"), "{h}");
        assert!(!h.contains("drop3") && !h.contains("drop9"), "{h}");
        assert_eq!(h.matches("<tr").count(), 2, "{h}");
        let merged = sheet(
            "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\"1\"/>\
<sheetData>\
<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>anchor</t></is></c></row>\
<row r=\"2\" hidden=\"0\"><c r=\"A2\"/></row>\
</sheetData>\
<mergeCells><mergeCell ref=\"A1:A3\"/></mergeCells>",
        );
        let h = render(&merged).unwrap();
        assert!(h.contains("rowspan=\"2\""), "{h}");
        let gaps = sheet(
            "<sheetData>\
<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>one</t></is></c></row>\
<row r=\"4\"><c r=\"A4\" t=\"inlineStr\"><is><t>four</t></is></c></row>\
</sheetData>",
        );
        assert_eq!(render(&gaps).unwrap().matches("<tr").count(), 4);
        let explicit_hidden = gaps.replace("r=\"4\"", "r=\"4\" hidden=\"1\"");
        let h = render(&explicit_hidden).unwrap();
        assert_eq!(h.matches("<tr").count(), 3);
        assert!(!h.contains("four"));
    }

    #[test]
    fn default_hidden_rows_bound_the_visible_matrix_and_merge_work_separately() {
        let records = "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\"true\"/>\
            <sheetData><row r=\"1\"><c r=\"A1\"><v>1</v></c></row>\
            <row r=\"1048576\"><c r=\"B1048576\" t=\"inlineStr\"><is><t>Last row</t></is></c></row></sheetData>";
        let html = render(&sheet(records)).unwrap();
        assert_eq!(html.matches("<tr").count(), 2, "{html}");
        assert!(html.contains("Last row"));

        let merged = format!("{records}<mergeCells><mergeCell ref=\"A1:A1048576\"/></mergeCells>");
        assert!(render(&sheet(&merged)).is_err());
    }

    #[test]
    fn widths_heights_and_merges() {
        let s = sheet("<sheetFormatPr defaultRowHeight=\"15\" defaultColWidth=\"9\"/>\
            <cols><col min=\"1\" max=\"1\" width=\"8.43\"/><col min=\"2\" max=\"2\" width=\"20\"/></cols>\
            <sheetData>\
            <row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>a</t></is></c><c r=\"B1\" t=\"inlineStr\"><is><t>b</t></is></c></row>\
            <row r=\"2\" ht=\"30\" customHeight=\"1\"><c r=\"A2\" t=\"inlineStr\"><is><t>c</t></is></c></row>\
            </sheetData>\
            <mergeCells count=\"1\"><mergeCell ref=\"A2:B2\"/></mergeCells>");
        let h = render(&s).unwrap();
        assert!(h.starts_with("<table") && h.ends_with("</table>"));
        assert!(h.contains("<col style=\"width:145px\">"), "{h}");
        assert!(h.contains("<col style=\"width:64px\">"), "{h}");
        assert!(h.contains("<tr style=\"height:40px\">"), "{h}");
        assert!(h.contains("<td colspan=\"2\""), "{h}");
        assert_eq!(h.matches("<td").count(), 3, "{h}");
        let overlap = sheet(
            "<sheetData><row r=\"1\"><c r=\"A1\"/></row></sheetData>\
            <mergeCells><mergeCell ref=\"A1:B2\"/><mergeCell ref=\"B2:C3\"/></mergeCells>",
        );
        assert!(render(&overlap).is_err());
    }

    #[test]
    fn shows_supported_negative_number_format_in_red_parentheses() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}"><cellXfs><xf numFmtId="40"/></cellXfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row r="1"><c r="A1"><v>-1234.5</v></c>
            <c r="B1"><v>1234.5</v></c></row></sheetData>"#,
        );
        let html =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert!(html.contains("color:#FF0000\">(1,234.50)</td>"), "{html}");
        assert!(html.contains(">1,234.50</td>"), "{html}");
        assert!(CellNumber::parse_parenthesized("#,##0;[Red](#,##0);").is_none());
    }

    #[test]
    fn source_grid_displays_new_numeric_sections_fractions_and_exponential_storage() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}">
            <numFmts><numFmt numFmtId="164" formatCode="$0.00;[Red]($0.00);0.000"/></numFmts>
            <cellXfs><xf numFmtId="164"/><xf numFmtId="12"/></cellXfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row r="1"><c r="A1"><v>-5.25E1</v></c>
            <c r="B1"><v>0</v></c><c r="C1" s="1"><v>1.5</v></c>
            </row></sheetData>"#,
        );
        let html =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert!(html.contains("color:#ff0000\">($52.50)</td>"), "{html}");
        assert!(html.contains(">0.000</td>"), "{html}");
        assert!(html.contains(">1 1/2</td>"), "{html}");
    }

    #[test]
    fn source_grid_masks_blank_number_and_text_sections() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}">
            <numFmts>
              <numFmt numFmtId="164" formatCode="$0.00;[Red]($0.00);;@"/>
              <numFmt numFmtId="165" formatCode=";;;"/>
              <numFmt numFmtId="166" formatCode=";0.0"/>
            </numFmts>
            <cellXfs><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="166"/></cellXfs>
            </styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row r="1">
            <c r="A1"><v>2</v></c>
            <c r="B1"><v>-4.5</v></c>
            <c r="C1"><f>A1-A1</f><v>-0.0</v></c>
            <c r="D1" t="inlineStr"><is><t>Visible text</t></is></c>
            <c r="E1" s="1" t="s"><v>0</v></c>
            <c r="F1" s="1"><v>36259</v></c>
            <c r="G1" s="2"><v>-120</v></c>
            <c r="H1" s="2"><v>95044</v></c>
            </row></sheetData>"#,
        );
        let strings = format!(r#"<sst xmlns="{NS}"><si><t>Concealed text</t></si></sst>"#);
        let html = render_sheet_layout(
            &input,
            Some(&styles),
            Some(&strings),
            "S",
            SheetDisplay::default(),
        )
        .unwrap();
        for content in [
            ">$2.00</td>",
            "color:#ff0000\">($4.50)</td>",
            ">Visible text</td>",
            ">120.0</td>",
        ] {
            assert!(html.contains(content), "{html}");
        }
        for content in ["Concealed text", "36259", ">0</td>", ">-0.0</td>", "95044"] {
            assert!(!html.contains(content), "{html}");
        }
    }

    #[test]
    fn source_grid_rejects_an_unresolved_blank_format() {
        let style = |definition: &str, base: &str| {
            format!(
                r#"<styleSheet xmlns="{NS}">{definition}{base}
            <cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#
            )
        };
        let cell_formats = r#"<numFmts><numFmt numFmtId="164" formatCode="0;0;;@"/></numFmts>"#;
        let input = sheet(r#"<sheetData><row><c s="1"><v>0</v></c></row></sheetData>"#);
        let with_row_default =
            sheet(r#"<sheetData><row s="1" customFormat="1"><c><v>0</v></c></row></sheetData>"#);
        let with_column_default = sheet(
            r#"<cols><col min="1" max="1" style="1"/></cols><sheetData><row><c><v>0</v></c></row></sheetData>"#,
        );
        let with_unknown_sign =
            sheet(r#"<sheetData><row><c s="1"><v>NaN</v></c></row></sheetData>"#);
        for (input, styles) in [
            (&with_row_default, style(cell_formats, "")),
            (&with_column_default, style(cell_formats, "")),
            (&with_unknown_sign, style(cell_formats, "")),
            (
                &input,
                style(
                    cell_formats,
                    r#"<cellStyleXfs><xf numFmtId="164"/></cellStyleXfs>"#,
                ),
            ),
            (
                &input,
                style(
                    r#"<numFmts><numFmt numFmtId="164" formatCode="[&gt;1]0;;"/></numFmts>"#,
                    "",
                ),
            ),
        ] {
            let error =
                render_sheet_layout(input, Some(&styles), None, "S", SheetDisplay::default())
                    .unwrap_err();
            assert!(
                error.to_string().contains("can hide cell values"),
                "{error}"
            );
        }
    }

    #[test]
    fn source_grid_resolves_inherited_number_formats_and_explicit_overrides() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}"><numFmts>
              <numFmt numFmtId="164" formatCode="0.00;-0.00;;&quot;Fixed&quot;"/>
            </numFmts><cellStyleXfs><xf numFmtId="0"/><xf numFmtId="164"/>
            <xf numFmtId="164" applyNumberFormat="false"/></cellStyleXfs>
            <cellXfs><xf numFmtId="0" xfId="0"/>
              <xf xfId="1" applyNumberFormat="0"/>
              <xf xfId="1" numFmtId="164"/>
              <xf xfId="1" numFmtId="0" applyNumberFormat="true"/>
              <xf xfId="0" numFmtId="164" applyNumberFormat="1"/>
              <xf xfId="2"/>
            </cellXfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row><c s="1"><v>4.125</v></c><c s="2"><v>-0.0</v></c>
            <c s="1" t="inlineStr"><is><t>Concealed text</t></is></c>
            <c s="3" t="inlineStr"><is><t>Explicit override</t></is></c>
            <c s="4"><v>-2.125</v></c>
            <c s="5" t="inlineStr"><is><t>Inactive base</t></is></c></row></sheetData>"#,
        );
        let render = |styles: &str| {
            render_sheet_layout(&input, Some(styles), None, "S", SheetDisplay::default())
        };
        let html = render(&styles).unwrap();
        for value in [
            ">4.13</td>",
            ">Fixed</td>",
            ">Explicit override</td>",
            ">-2.13</td>",
            ">Inactive base</td>",
        ] {
            assert!(html.contains(value), "{html}");
        }
        for value in ["Concealed text", ">-0.0</td>", ">0</td>"] {
            assert!(!html.contains(value), "{html}");
        }
        for invalid in [
            styles.replace(
                "xfId=\"1\" applyNumberFormat=\"0\"",
                "xfId=\"1\" numFmtId=\"0\" applyNumberFormat=\"0\"",
            ),
            styles.replace("xfId=\"1\" applyNumberFormat=\"0\"", "xfId=\"9\""),
            styles.replace(
                "<xf numFmtId=\"164\"/>",
                "<xf numFmtId=\"164\" xfId=\"0\"/>",
            ),
        ] {
            assert!(render(&invalid)
                .unwrap_err()
                .to_string()
                .contains("can hide cell values"));
        }
    }

    #[test]
    fn source_grid_renders_percentages_and_masks_the_blank_zero_section() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}">
            <numFmts><numFmt numFmtId="164" formatCode="0.00%;[Red](0.00%);;@"/></numFmts>
            <cellXfs><xf numFmtId="164"/></cellXfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row><c><v>0.032</v></c><c><v>-0.10255</v></c>
            <c><f>A1-A1</f><v>-0.0</v></c>
            <c t="inlineStr"><is><t>Visible label</t></is></c>
            <c><v>9999999999999.9949</v></c><c><v>9.9999999999999949E12</v></c>
            </row></sheetData>"#,
        );
        let html =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert!(html.contains(">3.20%</td>"), "{html}");
        assert!(html.contains("color:#ff0000\">(10.26%)</td>"), "{html}");
        assert!(html.contains(">Visible label</td>"), "{html}");
        assert_eq!(html.matches("</td>").count(), 6, "{html}");
        assert_eq!(
            html.matches(">999999999999999.49%</td>").count(),
            2,
            "{html}"
        );
        for incongruent in [">0</td>", "0.0%", "-0.0", "A1-A1"] {
            assert!(!html.contains(incongruent), "{html}");
        }
    }

    #[test]
    fn source_grid_escapes_fixed_text_from_a_number_format() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}"><numFmts>
            <numFmt numFmtId="164" formatCode="0;-0;0;&quot;&lt;span&gt;shown;&amp;&lt;/span&gt;&quot;"/>
            </numFmts><cellXfs><xf numFmtId="164"/></cellXfs></styleSheet>"#
        );
        let input = sheet(
            r#"<sheetData><row><c t="inlineStr"><is><t>Original text</t></is></c>
            <c t="str"><f>NOT_CACHED</f></c><c><v>-8</v></c></row></sheetData>"#,
        );
        let html =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert_eq!(
            html.matches("&lt;span&gt;shown;&amp;&lt;/span&gt;").count(),
            1,
            "{html}"
        );
        assert!(html.contains(">-8</td>"), "{html}");
        assert!(
            !html.contains("<span>shown;")
                && !html.contains("Original text")
                && !html.contains("NOT_CACHED"),
            "{html}"
        );
    }

    #[test]
    fn custom_number_format_definition_takes_precedence_for_its_id() {
        let styles = format!(
            r#"<styleSheet xmlns="{NS}">
            <numFmts><numFmt numFmtId="1" formatCode="yyyy-mm-dd"/></numFmts>
            <cellXfs><xf numFmtId="1"/></cellXfs></styleSheet>"#
        );
        let input = sheet(r#"<sheetData><row r="1"><c r="A1"><v>61</v></c></row></sheetData>"#);
        let html =
            render_sheet_layout(&input, Some(&styles), None, "S", SheetDisplay::default()).unwrap();
        assert!(html.contains(">1900-03-01</td>"), "{html}");
        let unsupported = styles.replace("yyyy-mm-dd", "&quot;local literal&quot;");
        assert!(render_sheet_layout(
            &input,
            Some(&unsupported),
            None,
            "S",
            SheetDisplay::default()
        )
        .is_err());
    }

    #[test]
    fn hidden_cells_and_unsafe_ranges() {
        let ok = sheet(
            "<cols><col min=\"1\" max=\"1\" width=\"5\" hidden=\"1\"/></cols>\
            <sheetData>\
            <row r=\"1\" ht=\"12\" customHeight=\"1\" hidden=\"1\"><c r=\"A1\"/></row>\
            <row r=\"2\"><c r=\"B2\" t=\"inlineStr\"><is><t>x</t></is></c></row>\
            </sheetData>",
        );
        let h = render(&ok).unwrap();
        assert!(!h.contains("<tr style=\"height:16px\">"), "{h}");
        assert!(h.contains("<col style=\"width:64px\">"), "{h}");
        assert_eq!(h.matches("<col ").count(), 1, "{h}");
        assert_eq!(h.matches("<td").count(), 1, "{h}");
        let noht = sheet("<sheetData><row r=\"1\" hidden=\"1\"><c r=\"A1\"/></row></sheetData>");
        assert!(!render(&noht).unwrap().contains("<tr"));
        let nowidth = sheet("<cols><col min=\"1\" max=\"1\" hidden=\"1\"/></cols><sheetData/>");
        assert!(!render(&nowidth).unwrap().contains("<col "));
        let huge_merge =
            sheet("<sheetData/><mergeCells><mergeCell ref=\"A1:XFD1048576\"/></mergeCells>");
        assert!(render(&huge_merge)
            .unwrap_err()
            .to_string()
            .contains("matrix"));
        let dup = sheet("<sheetData><row r=\"1\"><c r=\"A1\"/><c r=\"A1\"/></row></sheetData>");
        assert!(render(&dup).is_err());
        let bad = sheet("<sheetData><row r=\"1\"><c r=\"A\"/></row></sheetData>");
        assert!(render(&bad).is_err());
        let sparse =
            sheet("<sheetData><row r=\"2001\"><c r=\"A100\"/><c r=\"AB2001\"/></row></sheetData>");
        assert!(render(&sparse).is_err());
        let dtd = format!(
            "<!DOCTYPE w [<!ENTITY e \"x\">]><worksheet xmlns=\"{NS}\"><sheetData/></worksheet>"
        );
        assert!(render(&dtd).is_err());
    }

    #[test]
    fn rich_shared_unicode_and_styling() {
        let sst = format!("<sst xmlns=\"{NS}\" count=\"2\" uniqueCount=\"2\">\
            <si><t>a &amp; b</t></si>\
            <si><r><t>日本</t></r><rPr><i/></rPr><r><t>語</t></r><rPh sb=\"0\" eb=\"2\"><t>にほんご</t></rPh></si>\
            </sst>");
        let styles = format!("<styleSheet xmlns=\"{NS}\">\
            <numFmts count=\"1\"><numFmt numFmtId=\"164\" formatCode=\"#,##0.00\"/></numFmts>\
            <fonts count=\"2\"><font/><font><b/><color rgb=\"FFFF0000\"/></font></fonts>\
            <fills count=\"3\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill>\
            <fill><patternFill patternType=\"solid\"><fgColor rgb=\"FFFFFF00\"/></patternFill></fill></fills>\
            <cellXfs count=\"3\"><xf/><xf fontId=\"1\" fillId=\"2\" applyFont=\"1\"><alignment horizontal=\"center\" vertical=\"top\" wrapText=\"1\"/></xf>\
            <xf numFmtId=\"164\"/></cellXfs></styleSheet>");
        let s = sheet("<sheetData>\
            <row r=\"1\"><c r=\"A1\" t=\"s\"><v>1</v></c><c r=\"B1\" s=\"1\" t=\"s\"><v>0</v></c><c r=\"C1\" s=\"2\"><v>1234.5</v></c></row>\
            </sheetData>");
        let h = render_sheet_layout(&s, Some(&styles), Some(&sst), "S", SheetDisplay::default())
            .unwrap();
        assert!(h.contains("日本語</td>"), "{h}");
        assert!(!h.contains("にほんご"), "{h}");
        assert!(h.contains("a &amp; b"), "{h}");
        assert!(h.contains("font-weight:bold"), "{h}");
        assert!(h.contains("color:#FF0000"), "{h}");
        assert!(h.contains("background-color:#FFFF00"), "{h}");
        assert!(h.contains("text-align:center"), "{h}");
        assert!(h.contains("vertical-align:top"), "{h}");
        assert!(h.contains("white-space:normal"), "{h}");
        assert!(h.contains(">1,234.50</td>"), "{h}");
        let blank = format!("<styleSheet xmlns=\"{NS}\"><numFmts><numFmt numFmtId=\"164\" formatCode=\"\"/></numFmts><cellXfs><xf numFmtId=\"164\"/></cellXfs></styleSheet>");
        assert!(
            render_sheet_layout(&s, Some(&blank), Some(&sst), "S", SheetDisplay::default())
                .is_err()
        );
        let date = format!(
            "<styleSheet xmlns=\"{NS}\"><cellXfs><xf numFmtId=\"14\"/></cellXfs></styleSheet>"
        );
        let date_input =
            sheet("<sheetData><row r=\"1\"><c r=\"A1\"><v>1234.5</v></c></row></sheetData>");
        let h = render_sheet_layout(&date_input, Some(&date), None, "S", SheetDisplay::default())
            .unwrap();
        assert!(h.contains("5/18/03"), "{h}");
    }

    #[test]
    fn strict_ns_cached_values_and_inert_output() {
        let sns = "http://purl.oclc.org/ooxml/spreadsheetml/main";
        let s = format!("<worksheet xmlns=\"{sns}\"><sheetData>\
            <row r=\"1\"><c r=\"A1\"><f>SUM(B1:B2)</f><v>42</v></c><c r=\"B1\"><f>=1+1</f></c></row>\
            </sheetData></worksheet>");
        let h = render(&s).unwrap();
        assert!(h.contains(">42</td>"), "{h}");
        assert!(!h.contains("SUM"), "formula text must not render: {h}");
        assert!(
            !h.contains("<a ")
                && !h.contains("href")
                && !h.contains("script")
                && !h.contains("url("),
            "inert: {h}"
        );
        let big = format!(
            "<worksheet xmlns=\"{sns}\"><sheetData/><!--{}--></worksheet>",
            "x".repeat(9_000_000)
        );
        assert!(render(&big).is_err());
    }

    #[test]
    fn respects_view_hidden_zero_values_and_rejects_hidden_conditional_values() {
        let source = sheet("<sheetViews><sheetView workbookViewId=\"0\" showZeros=\"0\" showGridLines=\"false\"/></sheetViews>
            <sheetData><row r=\"1\"><c r=\"A1\"><v>0</v></c><c r=\"B1\"><v>2</v></c></row></sheetData>");
        let html = render(&source).unwrap();
        assert!(!html.contains(">0</td>"));
        assert!(html.contains(">2</td>") && html.contains("border:0"));
        let muted = source.replace("</worksheet>", "<conditionalFormatting sqref=\"B1\"><cfRule type=\"dataBar\"><dataBar showValue=\"false\"/></cfRule></conditionalFormatting></worksheet>");
        assert!(render(&muted)
            .unwrap_err()
            .to_string()
            .contains("hide cell values"));
    }
}
