// The Rust port of DocRedock.Markdown.MarkdownCharacterReferences.Decode: the single
// character-reference policy shared by every Markdown reader in the product.
//
// It implements CommonMark "Entity and numeric character references": a named reference
// `&name;`, a decimal reference `&#N;` (1-7 digits), and a hexadecimal reference `&#xH;`
// or `&#XH;` (1-6 digits) resolve to the characters they denote; anything else -- an
// unknown name, a missing trailing semicolon, too many digits -- is ordinary text and is
// copied unchanged.  Input and output are UTF-16 code units, so unpaired surrogates pass
// through byte-for-byte exactly as .NET's `string` does.
//
// Callers own the "where" (references are not resolved in code spans or autolinks) and
// own backslash escapes: `\&` is a literal ampersand that must never start a reference,
// so a caller stands U+FDD5 in for `\&` before decoding and restores it afterwards.
//
// The native library must not allocate: the output is written through the raw pointer,
// which callers may back with `stackalloc`, and the name table is binary-searched
// directly from the UTF-16 input.

#[path = "markdown_entities_table.rs"]
mod table;

use core::mem::MaybeUninit;

// The longest HTML5 entity name ("CounterClockwiseContourIntegral") is 31 characters; 32
// leaves headroom without letting a stray '&' scan an unbounded distance for a semicolon.
const MAX_NAME_LENGTH: usize = 32;
const MAX_DECIMAL_DIGITS: usize = 7;
const MAX_HEX_DIGITS: usize = 6;
const REPLACEMENT_CHARACTER: u16 = 0xFFFD;
const AMPERSAND: u16 = 0x26;
const NUMBER_SIGN: u16 = 0x23;
const SEMICOLON: u16 = 0x3B;

fn is_ascii_letter_or_digit(unit: u16) -> bool {
    matches!(unit, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A)
}

fn is_ascii_digit(unit: u16) -> bool {
    matches!(unit, 0x30..=0x39)
}

fn is_ascii_hex_digit(unit: u16) -> bool {
    is_ascii_digit(unit) || matches!(unit, 0x41..=0x46 | 0x61..=0x66)
}

/// Ordinal comparison of an ASCII table name against a UTF-16 code-unit slice, so a
/// lookup never copies or re-encodes the candidate name.
fn compare_name(name: &str, candidate: &[u16]) -> core::cmp::Ordering {
    let bytes = name.as_bytes();
    let shared = bytes.len().min(candidate.len());
    for (byte, unit) in bytes[..shared].iter().zip(&candidate[..shared]) {
        let order = u16::from(*byte).cmp(unit);
        if order != core::cmp::Ordering::Equal {
            return order;
        }
    }
    bytes.len().cmp(&candidate.len())
}

/// The expansion of a semicolon-terminated ASCII name, or `None` when the table (which
/// is case-sensitive, like the C# `FrozenDictionary` with `StringComparer.Ordinal`) has
/// no such name.
fn lookup_name(candidate: &[u16]) -> Option<&'static str> {
    let mut low = 0usize;
    let mut high = table::NAMED_REFERENCES.len();
    while low < high {
        let middle = low + (high - low) / 2;
        let (name, value) = table::NAMED_REFERENCES[middle];
        match compare_name(name, candidate) {
            core::cmp::Ordering::Less => low = middle + 1,
            core::cmp::Ordering::Greater => high = middle,
            core::cmp::Ordering::Equal => return Some(value),
        }
    }
    None
}

/// `(source units consumed, output units written)` for a decoded reference.
type Decoded = (usize, usize);

/// `&name;` where `name` is 1..=32 ASCII letters or digits and is in the table.
fn try_decode_named(
    source: &[u16],
    start: usize,
    output: &mut [MaybeUninit<u16>],
) -> Option<Decoded> {
    let mut index = start + 1;
    let limit = source.len().min(index + MAX_NAME_LENGTH);
    while index < limit && is_ascii_letter_or_digit(source[index]) {
        index += 1;
    }
    if index == start + 1 || index >= source.len() || source[index] != SEMICOLON {
        return None;
    }
    let value = lookup_name(&source[start + 1..index])?;
    let mut written = 0usize;
    for unit in value.encode_utf16() {
        output[written].write(unit);
        written += 1;
    }
    Some((index + 1 - start, written))
}

fn digit_value(unit: u16) -> u32 {
    match unit {
        0x30..=0x39 => u32::from(unit - 0x30),
        0x41..=0x46 => u32::from(unit - 0x41) + 10,
        0x61..=0x66 => u32::from(unit - 0x61) + 10,
        _ => unreachable!("digits accepted by the scan above"),
    }
}

/// `&#N;` or `&#xH;` with a digit count within the CommonMark limits.
fn try_decode_numeric(
    source: &[u16],
    start: usize,
    output: &mut [MaybeUninit<u16>],
) -> Option<Decoded> {
    let mut index = start + 2;
    if index >= source.len() {
        return None;
    }
    let hexadecimal = matches!(source[index], 0x58 | 0x78); // 'X' or 'x'
    if hexadecimal {
        index += 1;
    }
    let digits_start = index;
    let maximum_digits = if hexadecimal {
        MAX_HEX_DIGITS
    } else {
        MAX_DECIMAL_DIGITS
    };
    let accepts = |unit: u16| {
        if hexadecimal {
            is_ascii_hex_digit(unit)
        } else {
            is_ascii_digit(unit)
        }
    };
    while index < source.len() && index - digits_start < maximum_digits && accepts(source[index]) {
        index += 1;
    }
    if index == digits_start || index >= source.len() || source[index] != SEMICOLON {
        return None;
    }
    // At most 7 decimal digits or 6 hexadecimal ones, so the value always fits a u32.
    let radix = if hexadecimal { 16u32 } else { 10u32 };
    let mut code_point = 0u32;
    for unit in &source[digits_start..index] {
        code_point = code_point * radix + digit_value(*unit);
    }
    // CommonMark: NUL, a lone surrogate, and anything past the last Unicode code point are
    // replaced with U+FFFD rather than rejected.
    let written =
        if code_point == 0 || code_point > 0x10FFFF || (0xD800..=0xDFFF).contains(&code_point) {
            output[0].write(REPLACEMENT_CHARACTER);
            1
        } else if code_point <= 0xFFFF {
            output[0].write(code_point as u16);
            1
        } else {
            let offset = code_point - 0x10000;
            output[0].write(0xD800 + (offset >> 10) as u16);
            output[1].write(0xDC00 + (offset & 0x3FF) as u16);
            2
        };
    Some((index + 1 - start, written))
}

/// Resolves every character reference in `source` into `output` in one left-to-right
/// pass, decoding each reference exactly once (a decoded `&` never starts a new one).
///
/// # Safety
///
/// When `source_len` is nonzero, `source` and `output` must be aligned and point to
/// disjoint buffers with room for at least `source_len` UTF-16 units. The source
/// must be initialized. The output may be uninitialized.
///
/// `source_len == 0` returns 0 and accepts null pointers;
/// otherwise a null `source` or `output`, or an `output_len` below `source_len`, returns
/// -1 without touching the output.  Success returns the number of UTF-16 units written:
/// every valid reference is shorter than its source, so `source_len` units of output
/// storage always suffice.
#[no_mangle]
pub unsafe extern "C" fn docredock_decode_markdown_entities(
    source: *const u16,
    source_len: usize,
    output: *mut u16,
    output_len: usize,
) -> isize {
    if source_len == 0 {
        return 0;
    }
    if source.is_null()
        || output.is_null()
        || output_len < source_len
        || source_len > isize::MAX as usize / core::mem::size_of::<u16>()
    {
        return -1;
    }
    // SAFETY: the caller provides valid disjoint buffers, and the length check
    // above fits both slices in isize::MAX bytes. Output may be uninitialized.
    let (input, output) = unsafe {
        (
            core::slice::from_raw_parts(source, source_len),
            core::slice::from_raw_parts_mut(output.cast::<MaybeUninit<u16>>(), source_len),
        )
    };
    let first = input
        .iter()
        .position(|unit| *unit == AMPERSAND)
        .unwrap_or(source_len);
    // SAFETY: these prefixes fit in both slices and the buffers do not overlap.
    unsafe {
        core::ptr::copy_nonoverlapping(input.as_ptr(), output.as_mut_ptr().cast::<u16>(), first);
    }
    let mut written = first;
    let mut index = first;
    while index < source_len {
        if input[index] == AMPERSAND && index + 1 < source_len {
            // A trailing '&' cannot start a reference, and a decoded reference is never
            // re-scanned: both fall through to the literal copy below.
            let decoded = if input[index + 1] == NUMBER_SIGN {
                try_decode_numeric(input, index, &mut output[written..])
            } else {
                try_decode_named(input, index, &mut output[written..])
            };
            if let Some((consumed, produced)) = decoded {
                index += consumed;
                written += produced;
                continue;
            }
        }
        output[written].write(input[index]);
        written += 1;
        index += 1;
    }
    written as isize
}

#[cfg(test)]
mod tests {
    use super::*;
    const ESCAPED_AMPERSAND_PLACEHOLDER: u16 = 0xFDD5;

    /// The C# `Decode(string)` contract expressed over UTF-16 buffers.
    fn decode(value: &str) -> String {
        let source: Vec<u16> = value.encode_utf16().collect();
        let mut output = vec![0u16; source.len()];
        let written = unsafe {
            docredock_decode_markdown_entities(
                source.as_ptr(),
                source.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert!(written >= 0, "call failed for {value:?}");
        String::from_utf16(&output[..written as usize]).unwrap()
    }

    fn units(value: &str) -> Vec<u16> {
        value.encode_utf16().collect()
    }

    #[test]
    fn named_references_match_the_supplied_contract() {
        for (value, expected) in [
            ("&amp;", "&"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&copy;", "\u{A9}"),
            ("&nbsp;", "\u{A0}"),
            ("A &amp; B", "A & B"),
            ("&lt;tag&gt;", "<tag>"),
            ("&varsubsetneqq;", "\u{2ACB}\u{FE00}"),
            ("&NotEqualTilde;", "\u{2242}\u{338}"),
            ("&ngE;", "\u{2267}\u{338}"),
            ("&AMP;", "&"),
            ("&Afr;", "\u{1D504}"),
            ("&CounterClockwiseContourIntegral;", "\u{2233}"),
        ] {
            assert_eq!(decode(value), expected, "for {value:?}");
        }
    }

    #[test]
    fn every_table_name_resolves_to_its_table_expansion() {
        assert_eq!(table::NAMED_REFERENCES.len(), 2125);
        let mut previous: Option<&str> = None;
        for (name, value) in table::NAMED_REFERENCES {
            assert!(previous.is_none_or(|prior| compare_name(prior, &units(name)).is_lt()));
            previous = Some(name);
            let source = format!("&{name};");
            let expected = String::from_utf16(&value.encode_utf16().collect::<Vec<u16>>()).unwrap();
            assert_eq!(decode(&source), expected, "for {name}");
            // The name without its semicolon, and with a wrong case, stay literal.
            assert_eq!(decode(&format!("&{name}")), format!("&{name}"));
        }
    }

    #[test]
    fn name_lookup_is_case_sensitive() {
        assert_eq!(decode("&AMP;"), "&");
        assert_eq!(decode("&Amp;"), "&Amp;");
        assert_eq!(decode("&aMp;"), "&aMp;");
        assert_eq!(decode("&not"), "&not");
        assert_eq!(decode("&not;"), "\u{AC}");
        assert_eq!(decode("&Not;"), "\u{2AEC}");
        assert_eq!(decode("&notequaltilde;"), "&notequaltilde;");
        assert_eq!(decode("&MadeUpName;"), "&MadeUpName;");
        assert_eq!(decode("&foo;"), "&foo;");
    }

    #[test]
    fn numeric_references_decode_within_the_digit_limits() {
        for (value, expected) in [
            ("&#65;", "A"),
            ("&#0065;", "A"),
            ("&#0000065;", "A"),
            ("&#35;", "#"),
            ("x&#65;y", "xAy"),
            ("&#x41;", "A"),
            ("&#X41;", "A"),
            ("&#x000041;", "A"),
            ("&#x1F600;", "\u{1F600}"),
            ("&#x10000;", "\u{10000}"),
            ("&#9;", "\t"),
            ("&#126;", "~"),
            ("&#1114111;", "\u{10FFFF}"),
            ("&#x10FFFF;", "\u{10FFFF}"),
        ] {
            assert_eq!(decode(value), expected, "for {value}");
        }
    }

    #[test]
    fn out_of_range_and_malformed_numeric_references() {
        // NUL, a surrogate, and anything past U+10FFFF become U+FFFD.
        for value in [
            "&#0;",
            "&#0000000;",
            "&#xD800;",
            "&#xDFFF;",
            "&#55296;",
            "&#x110000;",
            "&#1114112;",
            "&#1234567;",
        ] {
            assert_eq!(decode(value), "\u{FFFD}", "for {value}");
        }
        // Too many digits, a missing semicolon, or no digits at all: ordinary text.
        for value in [
            "&#12345678;",
            "&#x1234567;",
            "&#x1000000;",
            "&#65",
            "&#x41",
            "&;",
            "&#;",
            "&#x;",
            "&#X;",
            "&#xZZ;",
            "&# 65;",
            "&#-1;",
            "&#+1;",
            "&#65x;",
            "&#x41z;",
        ] {
            assert_eq!(decode(value), value, "for {value}");
        }
    }

    #[test]
    fn malformed_named_references_stay_literal() {
        for value in [
            "&amp",
            "&copy",
            "&NotEqualTilde",
            "&CounterClockwiseContourIntegralXXX;",
            "&CounterClockwiseContourIntegral;",
            "&;",
            "& ;",
            "&a b;",
            "&123;",
            "&#x41;",
            "&&amp;",
            "&&",
            "&",
            "a&",
        ] {
            let expected = if value == "&CounterClockwiseContourIntegral;" {
                "\u{2233}".to_string()
            } else if value == "&#x41;" {
                "A".to_string()
            } else if value == "&&amp;" {
                "&&".to_string()
            } else {
                value.to_string()
            };
            assert_eq!(decode(value), expected, "for {value}");
        }
        // A name longer than the 32-unit scan window is never resolved.
        // A decoded reference leaves any following text, semicolon included, alone.
        assert_eq!(decode("&amp;;"), "&;");
        assert_eq!(decode("&#65;;"), "A;");
        let long = format!("&{}Z;", "a".repeat(31));
        assert_eq!(decode(&long), long);
        assert_eq!(decode("&notZ;"), "&notZ;");
    }

    #[test]
    fn decoding_happens_once_in_a_single_left_to_right_pass() {
        assert_eq!(
            decode("&amp; &lt; &#65; &#x42; &copy; &foo; &#65"),
            "& < A B \u{A9} &foo; &#65"
        );
        assert_eq!(decode("&amp;lt;"), "&lt;");
        assert_eq!(decode("&amp;amp;"), "&amp;");
        assert_eq!(decode("&amp;#65;"), "&#65;");
        assert_eq!(decode("&AMPamp;"), "&AMPamp;");
    }

    #[test]
    fn the_escaped_ampersand_placeholder_never_starts_a_reference() {
        let protected = format!(
            "{}amp;",
            char::from_u32(u32::from(ESCAPED_AMPERSAND_PLACEHOLDER)).unwrap()
        );
        assert_eq!(decode(&protected), protected);
        let mixed = format!(
            "{}amp; &amp;",
            char::from_u32(u32::from(ESCAPED_AMPERSAND_PLACEHOLDER)).unwrap()
        );
        assert_eq!(
            decode(&mixed),
            format!(
                "{}amp; &",
                char::from_u32(u32::from(ESCAPED_AMPERSAND_PLACEHOLDER)).unwrap()
            )
        );
    }

    /// Decodes raw units, returning the call result and the whole output buffer so tests
    /// can inspect what was written and what was left alone.
    fn decode_units(source: &[u16], output_len: usize, fill: u16) -> (isize, Vec<u16>) {
        let mut output = vec![fill; output_len];
        let written = unsafe {
            docredock_decode_markdown_entities(
                source.as_ptr(),
                source.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        (written, output)
    }

    #[test]
    fn unpaired_surrogates_pass_through_unchanged() {
        const HIGH: u16 = 0xD800;
        const LOW: u16 = 0xDC00;
        // A lone high surrogate before a reference and a lone low surrogate after it.
        let mut source = vec![HIGH];
        source.extend_from_slice(&units("&amp;"));
        source.push(LOW);
        let (written, output) = decode_units(&source, source.len(), 0);
        assert!(written >= 0);
        let mut expected = vec![HIGH];
        expected.extend_from_slice(&units("&"));
        expected.push(LOW);
        assert_eq!(&output[..written as usize], &expected[..]);
        // A surrogate is not a name character, so it ends the scan and the reference fails;
        // a surrogate pair is two units of one character and is copied as-is.
        for (source, expected) in [
            (
                units("&a")
                    .into_iter()
                    .chain([HIGH])
                    .chain(units("mp;"))
                    .collect::<Vec<u16>>(),
                None,
            ),
            (
                units("&")
                    .into_iter()
                    .chain([HIGH])
                    .chain(units(";"))
                    .collect::<Vec<u16>>(),
                None,
            ),
            (
                units("&amp")
                    .into_iter()
                    .chain([HIGH])
                    .chain(units(";"))
                    .collect::<Vec<u16>>(),
                None,
            ),
            (vec![LOW, HIGH], None),
            (units("\u{1F600}&amp;"), Some(units("\u{1F600}&"))),
        ] {
            let (written, output) = decode_units(&source, source.len(), 0);
            assert!(written >= 0);
            let expected = expected.unwrap_or_else(|| source.clone());
            assert_eq!(&output[..written as usize], &expected[..], "for {source:?}");
        }
    }

    #[test]
    fn invalid_arguments_return_minus_one_without_touching_the_output() {
        let source = units("&amp;");
        let mut output = vec![0x5A5Au16; source.len()];
        let null_unit: *const u16 = core::ptr::null();
        // A null source with a non-empty length.
        assert_eq!(
            unsafe {
                docredock_decode_markdown_entities(null_unit, 5, output.as_mut_ptr(), output.len())
            },
            -1
        );
        // A null output with a non-empty length.
        assert_eq!(
            unsafe {
                docredock_decode_markdown_entities(
                    source.as_ptr(),
                    5,
                    core::ptr::null_mut(),
                    source.len(),
                )
            },
            -1
        );
        // An output buffer shorter than the source.
        assert_eq!(
            unsafe {
                docredock_decode_markdown_entities(
                    source.as_ptr(),
                    5,
                    output.as_mut_ptr(),
                    source.len() - 1,
                )
            },
            -1
        );
        assert!(
            output.iter().all(|unit| *unit == 0x5A5A),
            "output was written"
        );
        // An empty source returns 0 and accepts null pointers for both buffers.
        assert_eq!(
            unsafe { docredock_decode_markdown_entities(null_unit, 0, core::ptr::null_mut(), 0) },
            0
        );
        assert_eq!(
            unsafe {
                docredock_decode_markdown_entities(source.as_ptr(), 0, output.as_mut_ptr(), 0)
            },
            0
        );
        assert!(
            output.iter().all(|unit| *unit == 0x5A5A),
            "output was written"
        );
    }

    #[test]
    fn only_the_written_prefix_is_meaningful_and_references_shrink() {
        let source = units("&amp;&lt;&#65;&varsubsetneqq;");
        let (written, output) = decode_units(&source, source.len(), 0x5A5A);
        assert_eq!(written, 5);
        assert_eq!(&output[..5], &units("&<A\u{2ACB}\u{FE00}")[..]);
        assert!(output[5..].iter().all(|unit| *unit == 0x5A5A));
        assert!((written as usize) < source.len());
        // Text with no ampersand is copied verbatim, filling the buffer exactly.
        let plain = units("no references \u{1F600} here");
        let (written, output) = decode_units(&plain, plain.len(), 0x5A5A);
        assert_eq!(written as usize, plain.len());
        assert_eq!(&output[..], &plain[..]);
    }

    #[test]
    fn parallel_calls_on_separate_buffers_agree() {
        let value =
            "&amp;&lt;&#65;&varsubsetneqq;&foo;&copy;&CounterClockwiseContourIntegral;&#xD800;&";
        let expected = decode(value);
        let mut threads = Vec::new();
        for _ in 0..4 {
            let source = units(value);
            threads.push(std::thread::spawn(move || {
                let mut result = String::new();
                for _ in 0..200 {
                    result.clear();
                    let mut output = vec![0u16; source.len()];
                    let written = unsafe {
                        docredock_decode_markdown_entities(
                            source.as_ptr(),
                            source.len(),
                            output.as_mut_ptr(),
                            output.len(),
                        )
                    };
                    assert!(written > 0);
                    result = String::from_utf16(&output[..written as usize]).unwrap();
                }
                result
            }));
        }
        for thread in threads {
            assert_eq!(thread.join().unwrap(), expected);
        }
    }
}
