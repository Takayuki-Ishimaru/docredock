//! Recognize blank sections and fixed text in Excel custom number formats.
//!
//! A blank section (empty, whitespace, a blank literal such as `""`, or spacing
//! like `_x`) hides the values that section applies to. Per Microsoft's "Review
//! guidelines for customizing a number format" the layout is: 1 section = all
//! numbers; 2 = positive+zero / negative; 3 = positive / negative / zero; 4
//! adds a text section. Callers reject unresolved formats that may hide values.

const MAX_INPUT_LEN: usize = 256;
const MAX_SECTIONS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct BlankSections<'a> {
    /// Positive, negative and zero sections in order: `None` when the selected
    /// section is blank (value hidden), `Some(trimmed original)` when nonblank.
    pub(crate) numeric: [Option<&'a str>; 3],
    /// The fourth section: `Blank` hides text values, `Literal` replaces the
    /// text with the quoted string, `Original` keeps the text unchanged.
    pub(crate) text: TextSection<'a>,
}

/// What the fourth (text) section of a format does to text values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TextSection<'a> {
    /// No fourth section, or a bare `@` with optional color: text is unchanged.
    Original,
    /// The section is blank (empty, whitespace, blank literal or spacing only).
    Blank,
    /// A single quoted string with optional color replaces the text.
    Literal(&'a str),
}

#[derive(Clone, Copy)]
struct Info<'a> {
    text: &'a str,
    blank: bool,
    has_at: bool,
}

/// Documented colour names; a colour token draws no glyphs, so it stays blank.
fn is_color(token: &str) -> bool {
    if token.len() > 8 {
        return false;
    }
    let t = token.to_ascii_lowercase();
    if matches!(
        t.as_str(),
        "black" | "blue" | "cyan" | "green" | "magenta" | "red" | "white" | "yellow"
    ) {
        return true;
    }
    t.strip_prefix("color")
        .filter(|number| {
            matches!(
                number.as_bytes(),
                [b'1'..=b'9'] | [b'1'..=b'9', b'0'..=b'9']
            )
        })
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=56).contains(&number))
}

/// Split on top-level semicolons and record whether the syntax is supported.
fn scan(code: &str) -> (Vec<Info<'_>>, bool) {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut blank = true;
    let mut has_at = false;
    let mut supported = true;
    let mut it = code.char_indices();
    while let Some((i, c)) = it.next() {
        match c {
            ';' => {
                out.push(Info {
                    text: &code[start..i],
                    blank,
                    has_at,
                });
                if out.len() == MAX_SECTIONS {
                    return (out, false);
                }
                blank = true;
                has_at = false;
                start = i + 1;
            }
            '"' => {
                // Consecutive pairs start and end adjacent literals; only
                // non-whitespace inside a literal is visible.
                let mut closed = false;
                for (_, q) in it.by_ref() {
                    if q == '"' {
                        closed = true;
                        break;
                    }
                    if !q.is_whitespace() {
                        blank = false;
                    }
                }
                if !closed {
                    supported = false;
                    break;
                }
            }
            '\\' | '*' => {
                let Some((_, target)) = it.next() else {
                    supported = false;
                    break;
                };
                if !target.is_whitespace() {
                    blank = false;
                }
            }
            '_' => {
                // Spacing reserves the width of any following character.
                if it.next().is_none() {
                    supported = false;
                    break;
                }
            }
            '[' => {
                let Some((end, _)) = it.find(|&(_, b)| b == ']') else {
                    supported = false;
                    break;
                };
                let token = &code[i + 1..end];
                if matches!(
                    token,
                    "h" | "hh" | "m" | "mm" | "s" | "ss" | "H" | "HH" | "M" | "MM" | "S" | "SS"
                ) {
                    blank = false;
                } else if !is_color(token) {
                    supported = false;
                }
            }
            ']' => supported = false,
            '@' => {
                has_at = true;
                blank = false;
            }
            _ => {
                if !c.is_whitespace() {
                    blank = false;
                }
            }
        }
    }
    out.push(Info {
        text: &code[start..],
        blank,
        has_at,
    });
    (out, supported)
}

pub(crate) fn replaces_text(code: &str) -> bool {
    if code.bytes().filter(|&b| b == b';').nth(2).is_none() {
        return false;
    }
    let (parts, _) = scan(code);
    parts.len() == 4 && !parts[3].has_at
}

/// Recognize formats that hide numeric values or replace displayed text.
pub(crate) fn parse(code: &str) -> Option<BlankSections<'_>> {
    if code.len() > 4 * MAX_INPUT_LEN || code.chars().count() > MAX_INPUT_LEN {
        return None;
    }
    let (parts, supported) = scan(code);
    if !supported {
        return None;
    }
    let n = parts.len();
    // The text section can start with a color directive, which draws no text.
    let mut text = TextSection::Original;
    if n == 4 {
        if parts[3].blank {
            text = TextSection::Blank;
        } else {
            let mut content = parts[3].text.trim();
            if let Some(directive) = content.strip_prefix('[') {
                let (color, rest) = directive.split_once(']')?;
                if !is_color(color) {
                    return None;
                }
                content = rest.trim_start();
            }
            if content != "@" {
                let literal = content.strip_prefix('"')?.strip_suffix('"')?;
                if literal.contains('"') {
                    return None;
                }
                text = TextSection::Literal(literal);
            }
        }
    }
    // The text placeholder has no meaning inside a numeric section.
    for part in parts.iter().take(3) {
        if part.has_at {
            return None;
        }
    }
    // Map sections onto positive, negative and zero per Microsoft's rules.
    let idx = match n {
        1 => [0, 0, 0],
        2 => [0, 1, 0],
        _ => [0, 1, 2],
    };
    let mut numeric = [None; 3];
    // A blank text section hides text; a literal replaces it. Either way the
    // caller must see the format even when no numeric section is blank.
    let mut hides = !matches!(text, TextSection::Original);
    for (slot, &i) in idx.iter().enumerate() {
        if parts[i].blank {
            hides = true;
        } else {
            numeric[slot] = Some(parts[i].text.trim());
        }
    }
    if !hides {
        return None;
    }
    Some(BlankSections { numeric, text })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bs(code: &str) -> BlankSections<'_> {
        parse(code).unwrap_or_else(|| panic!("rejected: {code}"))
    }

    #[test]
    fn empty_format_and_blank_literal_hide_all_numerics_only() {
        for code in ["", " ", "\"\"", "_ ", "\\ ", "* "] {
            let got = bs(code);
            assert_eq!(got.numeric, [None, None, None], "{code}");
            assert_eq!(got.text, TextSection::Original, "{code}");
        }
    }

    #[test]
    fn triple_semicolon_hides_numerics_and_text() {
        let got = bs(";;;");
        assert_eq!(got.numeric, [None, None, None]);
        assert_eq!(got.text, TextSection::Blank);
    }

    #[test]
    fn two_sections_apply_positive_and_zero_together() {
        let got = bs("0.00;");
        assert_eq!(got.numeric, [Some("0.00"), None, Some("0.00")]);
        assert_eq!(got.text, TextSection::Original);
        let got = bs(";0.00");
        assert_eq!(got.numeric, [None, Some("0.00"), None]);
    }

    #[test]
    fn three_and_four_sections_map_in_order() {
        assert_eq!(
            bs("0.00;-0.00;").numeric,
            [Some("0.00"), Some("-0.00"), None]
        );
        assert_eq!(bs("0.00;;0.00").numeric, [Some("0.00"), None, Some("0.00")]);
        assert_eq!(bs(";0.00;0.00").numeric, [None, Some("0.00"), Some("0.00")]);
        let got = bs("0.00;;;");
        assert_eq!(got.numeric, [Some("0.00"), None, None]);
        assert_eq!(got.text, TextSection::Blank);
        let got = bs("0.00;-$0.00;0.00;");
        assert_eq!(got.numeric, [Some("0.00"), Some("-$0.00"), Some("0.00")]);
        assert_eq!(got.text, TextSection::Blank);
        let got = bs("0;0;0;\" \"");
        assert_eq!(got.numeric, [Some("0"), Some("0"), Some("0")]);
        assert_eq!(got.text, TextSection::Blank);
    }

    #[test]
    fn fourth_section_refuses_mixed_placeholders() {
        let got = bs("0.00;;;@");
        assert_eq!(got.numeric, [Some("0.00"), None, None]);
        assert_eq!(got.text, TextSection::Original);
        assert_eq!(bs("0.00;;; @ ").numeric, [Some("0.00"), None, None]);
        for code in [
            "0.00;;;@\"\"",
            "0.00;;;\"\"@",
            "0.00;;;Text",
            "0.00;;;\"Text\"@",
        ] {
            assert!(parse(code).is_none(), "accepted: {code}");
        }
    }

    #[test]
    fn blank_forms_are_supported() {
        assert_eq!(bs("0.00;\"\";0.00").numeric[1], None);
        assert_eq!(bs("0.00;   ;0.00").numeric[1], None);
        assert_eq!(bs("0.00;_  _ ;0.00").numeric[1], None);
        assert_eq!(bs("0.00;\" \";0.00").numeric[1], None);
        assert_eq!(bs("0.00;\\ ;0.00").numeric[1], None);
        assert_eq!(bs("0.00;* ;0.00").numeric[1], None);
        assert_eq!(bs("0.00;\"\" _ \\ ;0.00").numeric[1], None);
        // Spacing reserves the width of any following character, including ';'.
        assert_eq!(bs("0.00;_);0.00").numeric[1], None);
        let got = bs("0.00;_;;0.00");
        assert_eq!(got.numeric, [Some("0.00"), None, Some("0.00")]);
        // A trailing spacing token still swallows the next semicolon, so this
        // is a two-section format: positive+zero visible, negative blank.
        let got = bs("0.00;_;");
        assert_eq!(got.numeric, [Some("0.00"), None, Some("0.00")]);
        assert_eq!(bs("0.00;[Red];0.00;").numeric[1], None);
    }

    #[test]
    fn nonblank_spacing_and_escapes_keep_the_section() {
        // The spacing token swallows the next semicolon, so the negative
        // section reads as `_;0.00`, followed by a blank text section.
        let got = bs("0.00;_;0.00;0.00;");
        assert_eq!(got.numeric, [Some("0.00"), Some("_;0.00"), Some("0.00")]);
        assert_eq!(got.text, TextSection::Blank);
        assert!(parse("0.00;_;0.00;0.00").is_none());
        let got = bs("0.00;0.00;0.00;\" \"");
        assert_eq!(got.numeric, [Some("0.00"), Some("0.00"), Some("0.00")]);
        assert_eq!(got.text, TextSection::Blank);
        // Unquoted text escapes are outside the supported fourth-section syntax.
        assert!(parse("0.00;0.00;0.00;\\t").is_none());
        let got = bs("0.00;;0.00;@");
        assert_eq!(got.numeric, [Some("0.00"), None, Some("0.00")]);
        assert_eq!(got.text, TextSection::Original);
        assert_eq!(bs("0.00;_-;0.00;").numeric[1], None);
    }

    #[test]
    fn separators_inside_tokens_are_not_splits() {
        let got = bs("0.00;_;\";\";\"\"");
        assert_eq!(got.numeric, [Some("0.00"), Some("_;\";\""), None]);
        let got = bs("0.00;\\;;\"\"");
        assert_eq!(got.numeric, [Some("0.00"), Some("\\;"), None]);
        let got = bs("0.00;[Red];\"\"");
        assert_eq!(got.numeric, [Some("0.00"), None, None]);
        assert_eq!(got.text, TextSection::Original);
    }

    #[test]
    fn malformed_or_unsupported_input_is_refused() {
        for code in [
            "0.00;\"a;0.00",
            "0.00;[Red;0.00",
            "0.00;\\",
            "0.00;_",
            "0.00;*",
            "0.00;@;0.00",
            "0.00;0.00;@",
            "@;;",
            "[>=100]0.00;;",
            "[Red][<=100];;",
            "0;;[DBNum1]",
            "0.00;;0.00;;",
            "0.00;0.00;0.00",
            "0.00",
            "General",
            "yyyy-mm-dd",
            "0.00%;0.00%;0.00%",
            &format!("0.00;;0.00;{}", "x".repeat(300)),
        ] {
            assert!(parse(code).is_none(), "accepted: {code}");
        }
    }

    #[test]
    fn fourth_section_quoted_text_literal_replaces_without_numeric_blank() {
        // A quoted literal is recognized even when no numeric section is blank.
        let got = bs("0;0;0;\"redacted\"");
        assert_eq!(got.numeric, [Some("0"), Some("0"), Some("0")]);
        assert_eq!(got.text, TextSection::Literal("redacted"));
        // Outer whitespace is trimmed; the literal interior is kept verbatim.
        let got = bs(" 0.00 ; (0.00) ; ; \" red \" ");
        assert_eq!(got.numeric, [Some("0.00"), Some("(0.00)"), None]);
        assert_eq!(got.text, TextSection::Literal(" red "));
        // Quote and injection characters are literal content, not syntax.
        let got = bs("0.00;;0.00;\"a;b\\c@d[Red]\"");
        assert_eq!(got.numeric, [Some("0.00"), None, Some("0.00")]);
        assert_eq!(got.text, TextSection::Literal("a;b\\c@d[Red]"));
        // Doubled quotes, mixed decorated literals and malformed fragments fail.
        for code in [
            "0;0;0;\"a\"\"b\"",
            "0;0;0;\"a\"\"",
            "0;0;0;\"\"\"a\"",
            "0;0;0;@\"a\"",
            "0;0;0;\"a\"@",
            "0;0;0;\"a\"[Red]",
            "0;0;0;\"a\"b",
            "0;0;0;b\"a\"",
            "0;0;0;\"a",
        ] {
            assert!(parse(code).is_none(), "accepted: {code}");
        }
    }

    #[test]
    fn colored_text_sections_apply_fixed_blank_and_original_display() {
        let fixed = bs(r#"0;-0;0; [Red] "red; @ [Blue]" "#);
        assert_eq!(fixed.numeric, [Some("0"), Some("-0"), Some("0")]);
        assert_eq!(fixed.text, TextSection::Literal("red; @ [Blue]"));
        assert!(replaces_text(r#"0;-0;0; [Red] "red; @ [Blue]" "#));
        assert_eq!(
            bs(r#"0;;0;[cOlOr56]"公開""#).text,
            TextSection::Literal("公開")
        );
        assert_eq!(bs("0;;0;[Blue] @").text, TextSection::Original);
        assert_eq!(bs(r#"0;-0;0;[Blue]" ""#).text, TextSection::Blank);
        assert!(parse("0;-0;0;[Blue]@").is_none());
        assert!(!replaces_text("0;-0;0;[Blue]@"));
        for code in [
            r#"0;-0;0;[Color+1]"a""#,
            r#"0;-0;0;[Color01]"a""#,
            r#"0;-0;0;[Color57]"a""#,
            r#"0;-0;0;[Blue][Red]"a""#,
            r#"0;-0;0;[Blue][>=1]"a""#,
            r#"0;-0;0;[Blue]"a"@"#,
            r#"0;-0;0;[Blue]"a""b""#,
            r#"0;-0;0;[Blue"a""#,
            "0;;0;@[Blue]",
        ] {
            assert!(parse(code).is_none(), "accepted: {code}");
        }
    }

    #[test]
    fn fixed_text_detection_covers_unicode_and_unresolved_replacements() {
        let japanese = "公".repeat(90);
        let code = format!("0;0;0;\"{japanese}\"");
        assert_eq!(bs(&code).text, TextSection::Literal(&japanese));
        for code in [
            format!("0;0;0;\"{}\"", japanese.repeat(3)),
            format!("[DBNum1]0;0;0;\"{japanese}\""),
            format!("0;0;0;\"{japanese}"),
        ] {
            assert!(replaces_text(&code), "{code}");
            assert!(parse(&code).is_none(), "{code}");
        }
        assert!(!replaces_text("0;0;0;\"prefix\"@"));
        assert!(!replaces_text("0\";;;\""));
    }

    #[test]
    fn trimmed_original_is_returned_for_nonblank_sections() {
        let got = bs(" 0.00 ; (0.00) ;\"\"");
        assert_eq!(got.numeric, [Some("0.00"), Some("(0.00)"), None]);
        assert_eq!(got.numeric[0].unwrap(), " 0.00 ".trim());
    }
}
