//! Bounded subset of Excel's custom numeric display formats (std-only).
//!
//! Accepts a strict whitelist: fixed-decimal sections (optionally grouped,
//! signed, parenthesized, currency-prefixed, or [Red]-colored) combined as
//! 1-3 fully specified positive;negative;zero sections, plus the simple
//! fraction patterns `# ?/?`, `0 ?/?` and `# ??/??`. Anything that could
//! hide the underlying value is refused.

const MAX_PRECISION: usize = 12;
const MAX_INPUT_LEN: usize = 64;
const MAX_MAGNITUDE: i128 = 15;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Decimal,
    Fraction { den_width: usize },
}

#[derive(Clone, Copy)]
struct Section {
    color: Option<&'static str>,
    prefix: Option<char>,
    grouping: bool,
    min_int: usize,
    precision: usize,
    percent: bool,
    explicit_sign: Option<char>,
    parens: bool,
}

pub(crate) struct NumericFormat {
    kind: Kind,
    sections: [Section; 3],
}

fn split_sections(code: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = code.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => depth = depth.checked_sub(1)?,
            b';' if depth == 0 => {
                parts.push(&code[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(&code[start..]);
    Some(parts)
}

fn parse_section(text: &str) -> Option<Section> {
    let mut section = Section {
        color: None,
        prefix: None,
        grouping: false,
        min_int: 0,
        precision: 0,
        percent: false,
        explicit_sign: None,
        parens: false,
    };
    let rest = match text.strip_prefix("[Red]") {
        Some(rest) => {
            section.color = Some("ff0000");
            rest
        }
        _ => text,
    };
    let mut chars = rest.chars().peekable();
    if let Some(&c @ ('+' | '-')) = chars.peek() {
        section.explicit_sign = Some(c);
        chars.next();
    }
    if chars.peek() == Some(&'(') {
        section.parens = true;
        chars.next();
    }
    if let Some(c @ ('$' | '\u{20ac}' | '\u{a5}')) = chars.peek().copied() {
        section.prefix = Some(c);
        chars.next();
    }
    let mut int_token = String::new();
    while let Some(c) = chars.next_if(|c| matches!(c, '#' | '0' | ',')) {
        int_token.push(c);
    }
    if int_token.is_empty() {
        return None;
    }
    if int_token.contains(',') {
        if int_token != "#,##0" {
            return None;
        }
        section.grouping = true;
        section.min_int = 1;
    } else {
        section.min_int = if int_token.chars().all(|c| c == '0') {
            int_token.len()
        } else if int_token.chars().all(|c| c == '#') {
            0
        } else {
            return None;
        };
    }
    if chars.next_if_eq(&'.').is_some() {
        while chars.next_if_eq(&'0').is_some() {
            section.precision += 1;
        }
    }
    if chars.next_if_eq(&'%').is_some() {
        section.percent = true;
    }
    if section.parens && chars.next_if_eq(&')').is_none() {
        return None;
    }
    if chars.next().is_some() || section.min_int + section.precision == 0 {
        return None;
    }
    Some(section)
}

pub(crate) fn parse(code: &str) -> Option<NumericFormat> {
    if code.is_empty() || code.len() > MAX_INPUT_LEN {
        return None;
    }
    let kind = match code {
        "# ?/?" | "0 ?/?" => Kind::Fraction { den_width: 1 },
        "# ??/??" => Kind::Fraction { den_width: 2 },
        _ => Kind::Decimal,
    };
    if kind != Kind::Decimal && code.contains(';') {
        return None;
    }
    let parts = if kind == Kind::Decimal {
        split_sections(code)?
    } else {
        vec![code]
    };
    if parts.len() > 3 || (parts.len() == 2 && kind == Kind::Decimal) {
        return None;
    }
    let mut sections = [Section {
        color: None,
        prefix: None,
        grouping: false,
        min_int: 0,
        precision: 0,
        percent: false,
        explicit_sign: None,
        parens: false,
    }; 3];
    if kind == Kind::Decimal {
        for (i, part) in parts.iter().enumerate() {
            sections[i] = parse_section(part)?;
            if sections[i].precision > MAX_PRECISION {
                return None;
            }
        }
        if parts.len() == 1 && (sections[0].parens || sections[0].explicit_sign.is_some()) {
            return None;
        }
        // Fill unused trailing sections from the first one. A lone section
        // keeps Excel's implicit minus for negatives.
        for i in parts.len()..3 {
            sections[i] = sections[0];
        }
        if parts.len() == 1 && !sections[1].parens {
            sections[1].explicit_sign = Some('-');
        }
    } else {
        // Fraction codes bypass parse_section; min_int flags the `0` whole variant.
        sections[0].min_int = usize::from(code.starts_with("0 "));
    }
    Some(NumericFormat { kind, sections })
}

/// Exact decimal split of a plain numeric literal: (negative, int digits, frac digits).
fn split_decimal(raw: &str) -> Option<(bool, &str, &str)> {
    let s = raw.trim();
    if s.is_empty() || s.len() > MAX_INPUT_LEN {
        return None;
    }
    let (neg, digits) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let mut dots = digits.split('.');
    let int = dots.next().unwrap_or("");
    let frac = match dots.next() {
        Some(f) => {
            if dots.next().is_some() {
                return None;
            }
            f
        }
        None => "",
    };
    if int.len() + frac.len() > MAX_INPUT_LEN || int.is_empty() && frac.is_empty() {
        return None;
    }
    let int = int.trim_start_matches('0');
    Some((neg, int, frac))
}

fn expand_exponent(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.len() > MAX_INPUT_LEN {
        return None;
    }
    let (mantissa, exponent) = raw.split_once(['e', 'E'])?;
    if mantissa.trim() != mantissa {
        return None;
    }
    let exponent = i64::from(exponent.parse::<i32>().ok()?);
    let (negative, int, frac) = split_decimal(mantissa)?;
    let digits = format!("{int}{frac}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some("0".into());
    }
    let leading_zeroes = digits.len() - significant.len();
    let point = int.len() as i64 + exponent - leading_zeroes as i64;
    let limit = MAX_INPUT_LEN as i64;
    if !(-limit..=limit).contains(&point) {
        return None;
    }
    let significant = significant.trim_end_matches('0');
    let mut expanded = String::new();
    if negative {
        expanded.push('-');
    }
    if point <= 0 {
        expanded.push('.');
        expanded.push_str(&"0".repeat((-point) as usize));
        expanded.push_str(significant);
    } else if point as usize >= significant.len() {
        expanded.push_str(significant);
        expanded.push_str(&"0".repeat(point as usize - significant.len()));
    } else {
        let (int, frac) = significant.split_at(point as usize);
        expanded.push_str(int);
        expanded.push('.');
        expanded.push_str(frac);
    }
    Some(expanded)
}

/// Round half away from zero at `precision` decimals; returns (int, frac) digit strings.
fn round_fixed(int: &str, frac: &str, precision: usize) -> (String, String) {
    let mut digits: Vec<u8> = int.bytes().map(|b| b - b'0').collect();
    digits.push(10); // separator
    let mut frac_digits: Vec<u8> = frac.bytes().map(|b| b - b'0').collect();
    frac_digits.resize(precision + 1, 0);
    let round_up = frac_digits[precision] >= 5;
    digits.extend_from_slice(&frac_digits[..precision]);
    if round_up {
        let mut i = digits.len() - 1;
        loop {
            if digits[i] == 10 {
                if i == 0 {
                    digits.insert(0, 1);
                    break;
                }
                i -= 1;
                continue;
            }
            if digits[i] < 9 {
                digits[i] += 1;
                break;
            }
            digits[i] = 0;
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
        }
    }
    let sep = digits.iter().position(|&d| d == 10).unwrap();
    let int_out: String = digits[..sep].iter().map(|&d| (b'0' + d) as char).collect();
    let frac_out: String = digits[sep + 1..]
        .iter()
        .map(|&d| (b'0' + d) as char)
        .collect();
    (int_out, frac_out)
}

fn group(int: &str) -> String {
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn render_decimal(section: &Section, int: &str, frac: &str) -> Option<String> {
    let percent_digits;
    let (int, frac) = if section.percent {
        percent_digits = format!("{int}{frac:0<2}");
        let (whole, remainder) = percent_digits.split_at(int.len() + 2);
        (whole.trim_start_matches('0'), remainder)
    } else {
        (int, frac)
    };
    if int.len() as i128 > MAX_MAGNITUDE {
        return None;
    }
    let (mut int, frac) = round_fixed(int, frac, section.precision);
    if section.percent && int.len() as i128 > MAX_MAGNITUDE {
        return None;
    }
    if int.is_empty() {
        int = if section.min_int == 0 && !frac.is_empty() {
            String::new()
        } else {
            "0".into()
        };
    }
    while int.len() < section.min_int {
        int.insert(0, '0');
    }
    if section.grouping {
        int = group(&int);
    }
    let mut body = int;
    if section.precision > 0 {
        body.push('.');
        body.push_str(&frac);
    }
    let mut out = String::new();
    if let Some(sign) = section.explicit_sign {
        out.push(sign);
    }
    if section.parens {
        out.push('(');
    }
    if let Some(p) = section.prefix {
        out.push(p);
    }
    out.push_str(&body);
    if section.percent {
        out.push('%');
    }
    if section.parens {
        out.push(')');
    }
    Some(out)
}

/// Render `# ?/?`, `0 ?/?` or `# ??/??` with a checked best-fraction search.
fn render_fraction(
    den_width: usize,
    zero_whole: bool,
    neg: bool,
    int: &str,
    frac: &str,
) -> Option<String> {
    if int.len() > MAX_MAGNITUDE as usize {
        return None;
    }
    let mut whole: u64 = if int.is_empty() { 0 } else { int.parse().ok()? };
    let max_den: u128 = if den_width == 1 { 9 } else { 99 };
    let fdigits: &str = &frac[..frac.len().min(MAX_PRECISION)];
    let fnum: u128 = if fdigits.is_empty() {
        0
    } else {
        fdigits.parse().ok()?
    };
    let fden: u128 = 10u128.pow(fdigits.len() as u32);
    let mut best_n = 0u128;
    let mut best_d = 1u128;
    let mut best_err = u128::MAX / 100;
    for d in 1..=max_den {
        let n = (2 * fnum * d + fden) / (2 * fden);
        let err = (fnum * d).abs_diff(n * fden);
        let cand = err * best_d;
        let cur = best_err * d;
        if cand < cur || (cand == cur && best_n == 0 && n > 0) {
            best_err = err;
            best_n = n;
            best_d = d;
        }
    }
    let mut out = String::new();
    if neg && (whole != 0 || best_n != 0) {
        out.push('-');
    }
    if best_n == best_d {
        whole += 1;
        best_n = 0;
    }
    if best_n == 0 {
        if whole == 0 {
            out.push(if zero_whole { '0' } else { ' ' });
        } else {
            out.push_str(&whole.to_string());
        }
        return Some(out);
    }
    let show_whole = whole != 0 || zero_whole;
    if show_whole {
        out.push_str(&whole.to_string());
        out.push(' ');
    } else {
        out.push(' ');
    }
    let num = format!("{best_n: >den_width$}/{best_d: >den_width$}");
    out.push_str(&num);
    Some(out)
}

impl NumericFormat {
    pub(crate) fn render(&self, raw: &str) -> Option<(String, Option<&'static str>)> {
        let expanded;
        let raw = if raw.contains(['e', 'E']) {
            expanded = expand_exponent(raw)?;
            expanded.as_str()
        } else {
            raw
        };
        let (neg, int, frac) = split_decimal(raw)?;
        let is_zero = int.is_empty() && frac.bytes().all(|b| b == b'0');
        match self.kind {
            Kind::Fraction { den_width } => {
                let zero_whole = matches!(self.sections[0].min_int, 1);
                let text = render_fraction(den_width, zero_whole, neg, int, frac)?;
                Some((text, self.sections[0].color))
            }
            Kind::Decimal => {
                let section = if is_zero {
                    self.sections[2]
                } else if neg {
                    self.sections[1]
                } else {
                    self.sections[0]
                };
                let text = render_decimal(&section, int, frac)?;
                Some((text, section.color))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(code: &str, raw: &str) -> Option<(String, Option<&'static str>)> {
        parse(code)?.render(raw)
    }

    #[test]
    fn independent_precision_per_section() {
        assert_eq!(show("0.0;-0.00;0", "1.234").unwrap().0, "1.2");
        assert_eq!(show("0.0;-0.00;0", "-1.234").unwrap().0, "-1.23");
        assert_eq!(show("0.0;-0.00;0.000", "0").unwrap().0, "0.000");
        assert_eq!(show("0.00", "1.005").unwrap().0, "1.01");
        assert_eq!(show("0.00", "-1.005").unwrap().0, "-1.01");
        assert_eq!(show("0", "0.5").unwrap().0, "1");
        assert_eq!(show("0", "2.5").unwrap().0, "3");
        assert_eq!(
            show("0.000000000000", "0.0000000000004").unwrap().0,
            "0.000000000000"
        );
        assert_eq!(
            show("0.000000000000", "0.0000000000005").unwrap().0,
            "0.000000000001"
        );
        assert!(parse("0.0000000000000").is_none()); // precision 13 > 12
    }

    #[test]
    fn zero_and_negative_zero_use_zero_section() {
        assert_eq!(show("0.00;(0.00);0", "0").unwrap().0, "0");
        assert_eq!(show("0.00;(0.00);0", "-0").unwrap().0, "0");
        assert_eq!(show("0.00;(0.00);0", "-0.000").unwrap().0, "0");
        assert_eq!(show("0.00;(0.00);0", "-0.005").unwrap().0, "(0.01)");
        assert_eq!(show("0.00;(0.00);0", "-0.004").unwrap().0, "(0.00)");
    }

    #[test]
    fn sign_punctuation_and_parentheses_follow_selected_section() {
        assert_eq!(show("+0.00;-0.00;0.00", "1.5").unwrap().0, "+1.50");
        assert_eq!(show("+0.00;-0.00;0.00", "-1.5").unwrap().0, "-1.50");
        assert_eq!(show("0.00;(0.00);0.00", "-1.5").unwrap().0, "(1.50)");
        assert_eq!(show("0.00;(0.00);0.00", "1.5").unwrap().0, "1.50");
        assert_eq!(show("0.00;0.00;0.00", "-1.5").unwrap().0, "1.50");
        assert_eq!(show("0.00;-$0.00;0.00", "-1.5").unwrap().0, "-$1.50");
    }

    #[test]
    fn currency_prefixes_and_grouping() {
        assert_eq!(show("$0.00", "12.5").unwrap().0, "$12.50");
        assert_eq!(show("$#,##0.00", "1234567.891").unwrap().0, "$1,234,567.89");
        assert_eq!(show("\u{20ac}0.00", "-3").unwrap().0, "-\u{20ac}3.00");
        assert_eq!(
            show("\u{a5}#,##0.00", "999999.995").unwrap().0,
            "\u{a5}1,000,000.00"
        );
        assert_eq!(
            show("$#,##0.00;-$#,##0.00;$0.00", "-5000").unwrap().0,
            "-$5,000.00"
        );
    }

    #[test]
    fn red_sections_report_css_color_without_hash() {
        let (text, color) = show("[Red]0.00;[Red](0.00);0.00", "-2.718").unwrap();
        assert_eq!((text.as_str(), color), ("(2.72)", Some("ff0000")));
        let (_, color) = show("[Red]0.00;[Red](0.00);0.00", "2.718").unwrap();
        assert_eq!(color, Some("ff0000"));
        let (_, color) = show("[Red]0.00;[Red](0.00);0.00", "0").unwrap();
        assert_eq!(color, None);
        assert!(parse("[Blue]0.00").is_none());
    }

    #[test]
    fn percentage_sections_scale_selected_value_exactly() {
        assert_eq!(
            show("0.00%;[Red](0.00%);0.000", "0.00005").unwrap().0,
            "0.01%"
        );
        let (negative, color) = show("0.0%;[Red](0.00%);0.000", "-0.00005").unwrap();
        assert_eq!((negative.as_str(), color), ("(0.01%)", Some("ff0000")));
        assert_eq!(show("0.0%;-0.00%;0.000", "0.125").unwrap().0, "12.5%");
        assert_eq!(show("0.0%;-0.00%;0.000", "-0.125").unwrap().0, "-12.50%");
        assert_eq!(show("0.0%;-0.00%;0.000", "0").unwrap().0, "0.000");
        assert_eq!(show("0.0%;-0.00%;0.000", "-0").unwrap().0, "0.000");
        assert_eq!(show("0.000%;0.000%;0", "0.00005").unwrap().0, "0.005%");
        assert_eq!(
            show("0.00%;0.00%;0", "9999999999999.9949").unwrap().0,
            "999999999999999.49%"
        );
        assert!(show("0.00%;0.00%;0", "9999999999999.99999").is_none());
        assert_eq!(
            show("#,##0.00%;#,##0.00%;0", "9999.99999").unwrap().0,
            "1,000,000.00%"
        );
    }

    #[test]
    fn percentage_sections_preserve_scientific_decimal_precision() {
        let code = "0.00%;[Red](0.00%);0.000";
        for (plain, scientific) in [
            ("9999999999999.9949", "9.9999999999999949E12"),
            ("0.00005", "005E-5"),
            ("0.00005", "0.005e-2"),
            ("-1.00005", "-0.00100005e+3"),
            ("0", "-0e-300"),
        ] {
            assert_eq!(
                show(code, scientific).unwrap(),
                show(code, plain).unwrap(),
                "{scientific}"
            );
        }
        for malformed in ["1ee2", "1 e2", "1e", "1e2147483647", "1e-2147483648"] {
            assert!(show(code, malformed).is_none(), "{malformed}");
        }
    }

    #[test]
    fn fractions_are_checked_and_bounded() {
        assert_eq!(show("# ?/?", "1.5").unwrap().0, "1 1/2");
        assert_eq!(show("# ?/?", "0.25").unwrap().0, " 1/4");
        assert_eq!(show("# ?/?", "2").unwrap().0, "2");
        assert_eq!(show("# ?/?", "-1.25").unwrap().0, "-1 1/4");
        assert_eq!(show("# ?/?", "0.1").unwrap().0, " 1/9");
        assert_eq!(show("# ??/??", "0.001").unwrap().0, " ");
        assert_eq!(show("# ??/??", "0.5").unwrap().0, "  1/ 2");
        assert_eq!(show("0 ?/?", "0.5").unwrap().0, "0 1/2");
        assert_eq!(show("# ??/??", "0.333").unwrap().0, "  1/ 3");
        assert_eq!(show("# ??/??", "1.05").unwrap().0, "1  1/20");
        assert_eq!(show("# ?/?", "0.9999").unwrap().0, "1");
    }

    #[test]
    fn unknown_or_suppressing_syntax_is_refused() {
        for code in [
            "",
            "General",
            "0.00%%",
            "0.00%0",
            "%0.00",
            "0.%0",
            "0.00%;0.00%;0.00%0",
            "0.00;-0.00",
            "0.00;-0.00;0.00;-Text",
            "[>1]0.00;0.00;0.00",
            "[>=1]0.00;0.00;0.00",
            "[Red][0]0.00",
            "\"$\"0.00",
            "0\\0",
            "#,###0.00",
            "0.0#0",
            "0..00",
            ".00",
            "0.00;",
            ";0.00;0.00",
            "-;-;0.00",
            "0.00;(0.00",
            "0.00;)0.00",
            "yyyy-mm-dd",
            "0.00E+00",
            "# ?/?;0.00",
            "# ???/???",
            &format!("0.{}", "0".repeat(13)),
            &"9".repeat(65),
        ] {
            assert!(parse(code).is_none(), "accepted: {code}");
        }
    }

    #[test]
    fn non_finite_errors_and_magnitude_limits() {
        assert!(show("0.00", "NaN").is_none());
        assert!(show("0.00", "inf").is_none());
        assert_eq!(show("0.00", "1e5").unwrap().0, "100000.00");
        assert!(show("0.00", "1e16").is_none());
        assert!(show("0.00", "").is_none());
        assert!(show("0.00", "12,34").is_none());
        assert!(show("0.00", &format!("{}0", "9".repeat(15))).is_none());
        assert_eq!(
            show("0.00", &"9".repeat(15)).unwrap().0,
            format!("{}.00", "9".repeat(15))
        );
        assert!(show("# ?/?", &format!("{}0", "9".repeat(15))).is_none());
    }
}
